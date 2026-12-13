//! Live model discovery and 3-layer model capability enrichment.
//!
//! Resolution precedence for every discovered model:
//! 1. **Layer 1 — Live Provider API**: fields returned directly by the provider's
//!    model-listing endpoint (OpenRouter, Gemini, Ollama `/api/show`, LM Studio,
//!    Anthropic, vLLM / extended OpenAI-compatible `/models`).
//! 2. **Layer 2 — Local Cached Public Spec Catalog**: `~/.agverse/cache/model_catalog.json`
//!    (24h TTL, lazily fetched with short timeout from `models.dev/api.json` and
//!    OpenRouter's public `/api/v1/models` catalog; silently degrades offline).
//! 3. **Layer 3 — Built-in Rust Registry**: `crate::model_capabilities::lookup_capabilities`.

use crate::config::{ApiMode, ProviderModelEntry, resolve_env_value};
use crate::model_capabilities::{self, DEFAULT_CONTEXT_TOKENS, ModelCapabilities};
use crate::provider_catalog::{AuthKind, DiscoveryMode, ProviderPresetDef, match_preset};
use anyhow::{Context, Result};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CATALOG_TTL_SECS: u64 = 24 * 60 * 60;
const CATALOG_FETCH_TIMEOUT_SECS: u64 = 4;
const DISCOVERY_TIMEOUT_SECS: u64 = 15;
const OLLAMA_SHOW_CONCURRENCY: usize = 8;
const OLLAMA_SHOW_LIMIT: usize = 32;

const MODELS_DEV_URL: &str = "https://models.dev/api.json";
const OPENROUTER_PUBLIC_MODELS_URL: &str = "https://openrouter.ai/api/v1/models";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CapabilitySource {
    ProviderApi,
    PublicCatalog,
    BuiltinRegistry,
    Fallback,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredModel {
    pub model_id: String,
    pub suggested_key: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owned_by: Option<String>,
    pub context_tokens: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    pub supports_thinking: bool,
    #[serde(default)]
    pub always_thinking: bool,
    pub effort_levels: Vec<String>,
    pub supports_images: bool,
    pub context_presets: Vec<usize>,
    pub is_chat_model: bool,
    pub recommended: bool,
    pub source: CapabilitySource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverModelsRequest {
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default)]
    pub api_mode: Option<ApiMode>,
    #[serde(default)]
    pub refresh_catalog: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverModelsResponse {
    pub models: Vec<DiscoveredModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_preset_id: Option<String>,
    pub discovery_source: String,
    pub catalog_used: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    pub latency_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionTestResponse {
    pub ok: bool,
    pub latency_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_count: Option<usize>,
    pub message: String,
}

/// Raw fields extracted directly from a provider's model listing endpoint.
#[derive(Debug, Clone, Default)]
struct RawProviderModel {
    model_id: String,
    display_name: Option<String>,
    owned_by: Option<String>,
    context_tokens: Option<usize>,
    max_output_tokens: Option<u32>,
    supports_thinking: Option<bool>,
    always_thinking: Option<bool>,
    effort_levels: Option<Vec<String>>,
    supports_images: Option<bool>,
    is_chat_override: Option<bool>,
}

/// Spec metadata cached from public model catalogs (Layer 2).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CatalogSpecEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_thinking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub always_thinking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_levels: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_images: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct CachedCatalog {
    fetched_at_epoch_secs: u64,
    entries: HashMap<String, CatalogSpecEntry>,
}

static MEMORY_CATALOG: OnceLock<RwLock<Option<CachedCatalog>>> = OnceLock::new();

fn catalog_lock() -> &'static RwLock<Option<CachedCatalog>> {
    MEMORY_CATALOG.get_or_init(|| RwLock::new(None))
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn is_local_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("://localhost")
        || lower.contains("://127.0.0.1")
        || lower.contains("://[::1]")
        || lower.contains("://0.0.0.0")
}

fn build_http_client(timeout_secs: u64, local: bool) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .connect_timeout(Duration::from_secs(6));
    if local {
        builder = builder.no_proxy();
    }
    builder.build().context("failed to build HTTP client")
}

/// Normalize a model ID for cross-provider catalog lookup.
fn catalog_lookup_keys(model_id: &str) -> Vec<String> {
    let raw = model_id.trim().to_ascii_lowercase();
    let stripped_tag = raw.split(':').next().unwrap_or(&raw).to_string();
    let mut keys = Vec::with_capacity(4);
    if !raw.is_empty() {
        keys.push(raw.clone());
    }
    if stripped_tag != raw && !stripped_tag.is_empty() {
        keys.push(stripped_tag.clone());
    }
    if let Some((_, tail)) = stripped_tag.rsplit_once('/')
        && !tail.is_empty()
    {
        keys.push(tail.to_string());
    }
    keys
}

/// Derive a short, clean display key from an upstream model ID (e.g.
/// `nvidia/nemotron-3.5-lightning-30b-a3b` -> `nemotron-3.5-lightning-30b-a3b`).
pub fn suggest_model_key(model_id: &str) -> String {
    let trimmed = model_id.trim();
    if let Some((_, tail)) = trimmed.rsplit_once('/')
        && !tail.is_empty()
    {
        return tail.to_string();
    }
    trimmed.to_string()
}

/// Build sensible context window presets for a given maximum context length.
pub fn build_context_presets(context_tokens: usize) -> Vec<usize> {
    let mut presets = Vec::new();
    if context_tokens >= 128_000 {
        presets.push(128_000);
    }
    if context_tokens >= 256_000 && context_tokens < 1_000_000 {
        presets.push(context_tokens);
    } else if context_tokens >= 1_000_000 {
        presets.push(256_000);
        presets.push(1_000_000);
        if context_tokens > 1_000_000 {
            presets.push(context_tokens);
        }
    } else if context_tokens > 128_000 {
        presets.push(context_tokens);
    } else if context_tokens > 0 {
        presets.push(context_tokens);
    }
    presets.sort_unstable();
    presets.dedup();
    presets
}

/// Heuristic filter to separate chat/agent models from embeddings, audio, image-gen,
/// moderation, and rerank endpoints returned by `/models`.
pub fn is_likely_chat_model(model_id: &str) -> bool {
    let id = model_id.trim().to_ascii_lowercase();
    if id.is_empty() {
        return false;
    }
    const NON_CHAT_MARKERS: &[&str] = &[
        "embed",
        "rerank",
        "whisper",
        "tts-",
        "-tts",
        "speech",
        "transcribe",
        "dall-e",
        "gpt-image",
        "imagen",
        "stable-diffusion",
        "flux-",
        "sdxl",
        "moderation",
        "omni-moderation",
        "babbage-002",
        "davinci-002",
        "text-davinci",
        "text-curie",
        "text-babbage",
        "text-ada",
        "realtime-preview",
        "audio-preview",
        "sora",
        "veo-",
        "lyria",
        "chirp",
        "guard",
        "shieldgemma",
        "reward",
        "parse",
        "ocr",
        "nvclip",
        "deplot",
        "kosmos",
        "paligemma",
        "vila",
        "riva",
        "canary",
        "parakeet",
        "nemoretriever",
        "nv-embed",
        "bge-",
        "e5-",
    ];
    !NON_CHAT_MARKERS.iter().any(|marker| id.contains(marker))
}

fn load_disk_catalog(path: &Path) -> Option<CachedCatalog> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<CachedCatalog>(&raw).ok()
}

fn save_disk_catalog(path: &Path, catalog: &CachedCatalog) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(catalog) {
        let _ = std::fs::write(path, json);
    }
}

fn is_catalog_fresh(catalog: &CachedCatalog) -> bool {
    let now = now_epoch_secs();
    now.saturating_sub(catalog.fetched_at_epoch_secs) < CATALOG_TTL_SECS
        && !catalog.entries.is_empty()
}

/// Parse `models.dev/api.json` into normalized [`CatalogSpecEntry`] records.
fn parse_models_dev_catalog(root: &Value, out: &mut HashMap<String, CatalogSpecEntry>) {
    let Some(providers) = root.as_object() else {
        return;
    };
    for (_provider_id, provider_val) in providers {
        let Some(models) = provider_val.get("models").and_then(Value::as_object) else {
            continue;
        };
        for (model_key, model_val) in models {
            let id = model_val
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or(model_key.as_str());
            let display_name = model_val
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string);
            let limit = model_val.get("limit");
            let context_tokens = limit
                .and_then(|l| l.get("context"))
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .filter(|&v| v > 0);
            let max_output_tokens = limit
                .and_then(|l| l.get("output"))
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&v| v > 0);
            let supports_thinking = model_val.get("reasoning").and_then(Value::as_bool);
            let supports_images = model_val
                .get("modalities")
                .and_then(|m| m.get("input"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("image")))
                });
            let effort_levels = if supports_thinking == Some(true) {
                Some(default_effort_levels_for_id(id))
            } else {
                None
            };

            let entry = CatalogSpecEntry {
                display_name,
                context_tokens,
                max_output_tokens,
                supports_thinking,
                always_thinking: None,
                effort_levels,
                supports_images,
            };
            insert_catalog_entry(out, id, entry);
        }
    }
}

/// Parse OpenRouter `/api/v1/models` JSON into normalized [`CatalogSpecEntry`] records.
fn parse_openrouter_catalog(root: &Value, out: &mut HashMap<String, CatalogSpecEntry>) {
    let Some(data) = root.get("data").and_then(Value::as_array) else {
        return;
    };
    for item in data {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        let display_name = item.get("name").and_then(Value::as_str).map(str::to_string);
        let context_tokens = item
            .get("context_length")
            .and_then(Value::as_u64)
            .or_else(|| {
                item.get("top_provider")
                    .and_then(|tp| tp.get("context_length"))
                    .and_then(Value::as_u64)
            })
            .and_then(|v| usize::try_from(v).ok())
            .filter(|&v| v > 0);
        let max_output_tokens = item
            .get("top_provider")
            .and_then(|tp| tp.get("max_completion_tokens"))
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&v| v > 0);
        let supports_images = item
            .get("architecture")
            .and_then(|a| a.get("input_modalities"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("image")))
            });
        let supports_thinking = item
            .get("supported_parameters")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter().any(|v| {
                    v.as_str().is_some_and(|s| {
                        matches!(s, "reasoning" | "include_reasoning" | "reasoning_effort")
                    })
                })
            });
        let effort_levels = if supports_thinking == Some(true) {
            Some(default_effort_levels_for_id(id))
        } else {
            None
        };

        let entry = CatalogSpecEntry {
            display_name,
            context_tokens,
            max_output_tokens,
            supports_thinking,
            always_thinking: None,
            effort_levels,
            supports_images,
        };
        insert_catalog_entry(out, id, entry);
    }
}

fn insert_catalog_entry(
    out: &mut HashMap<String, CatalogSpecEntry>,
    id: &str,
    entry: CatalogSpecEntry,
) {
    for key in catalog_lookup_keys(id) {
        out.entry(key)
            .and_modify(|existing| merge_catalog_entry(existing, &entry))
            .or_insert_with(|| entry.clone());
    }
}

fn merge_catalog_entry(dst: &mut CatalogSpecEntry, src: &CatalogSpecEntry) {
    if dst.display_name.is_none() {
        dst.display_name = src.display_name.clone();
    }
    if dst.context_tokens.is_none() {
        dst.context_tokens = src.context_tokens;
    }
    if dst.max_output_tokens.is_none() {
        dst.max_output_tokens = src.max_output_tokens;
    }
    if dst.supports_thinking.is_none() {
        dst.supports_thinking = src.supports_thinking;
    }
    if dst.always_thinking.is_none() {
        dst.always_thinking = src.always_thinking;
    }
    if dst.effort_levels.is_none() {
        dst.effort_levels = src.effort_levels.clone();
    }
    if dst.supports_images.is_none() {
        dst.supports_images = src.supports_images;
    }
}

fn default_effort_levels_for_id(model_id: &str) -> Vec<String> {
    let builtin = model_capabilities::lookup_capabilities(model_id);
    if !builtin.effort_levels.is_empty() {
        return builtin.effort_levels;
    }
    let id = model_id.to_ascii_lowercase();
    if id.contains("claude") || id.contains("grok") {
        vec![
            "low".into(),
            "medium".into(),
            "high".into(),
            "xhigh".into(),
            "max".into(),
        ]
    } else if id.starts_with("gpt-5")
        || id.starts_with("o1")
        || id.starts_with("o3")
        || id.starts_with("o4")
        || id.contains("/gpt-5")
        || id.contains("/o3")
        || id.contains("/o4")
    {
        vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()]
    } else {
        vec!["low".into(), "medium".into(), "high".into()]
    }
}

/// Synchronously read the local Layer 2 catalog if already cached in memory or on disk.
/// Never performs network I/O.
pub fn lookup_cached_catalog_sync(model_id: &str) -> Option<CatalogSpecEntry> {
    let keys = catalog_lookup_keys(model_id);
    {
        let guard = catalog_lock().read();
        if let Some(ref cat) = *guard {
            for k in &keys {
                if let Some(entry) = cat.entries.get(k) {
                    return Some(entry.clone());
                }
            }
            return None;
        }
    }

    let disk_path = crate::paths::get_model_catalog_cache_path();
    let loaded = load_disk_catalog(&disk_path);
    let result = loaded.as_ref().and_then(|cat| {
        keys.iter()
            .find_map(|k| cat.entries.get(k).cloned())
    });
    if let Some(cat) = loaded {
        *catalog_lock().write() = Some(cat);
    }
    result
}

/// Ensure the Layer 2 public spec catalog is loaded (memory → disk → short-timeout fetch).
async fn load_or_fetch_public_catalog(force_refresh: bool) -> Option<CachedCatalog> {
    if !force_refresh {
        if let Some(cat) = catalog_lock().read().clone()
            && is_catalog_fresh(&cat)
        {
            return Some(cat);
        }
        let disk_path = crate::paths::get_model_catalog_cache_path();
        if let Some(cat) = load_disk_catalog(&disk_path) {
            if is_catalog_fresh(&cat) {
                *catalog_lock().write() = Some(cat.clone());
                return Some(cat);
            }
            // Keep stale disk cache as fallback in case offline fetch fails.
            *catalog_lock().write() = Some(cat);
        }
    }

    let client = match build_http_client(CATALOG_FETCH_TIMEOUT_SECS, false) {
        Ok(c) => c,
        Err(_) => return catalog_lock().read().clone(),
    };

    let mut entries: HashMap<String, CatalogSpecEntry> = HashMap::new();
    let (models_dev_res, openrouter_res) = tokio::join!(
        fetch_json_silent(&client, MODELS_DEV_URL),
        fetch_json_silent(&client, OPENROUTER_PUBLIC_MODELS_URL),
    );

    if let Some(val) = openrouter_res {
        parse_openrouter_catalog(&val, &mut entries);
    }
    if let Some(val) = models_dev_res {
        parse_models_dev_catalog(&val, &mut entries);
    }

    if entries.is_empty() {
        return catalog_lock().read().clone();
    }

    let fresh = CachedCatalog {
        fetched_at_epoch_secs: now_epoch_secs(),
        entries,
    };
    let disk_path = crate::paths::get_model_catalog_cache_path();
    save_disk_catalog(&disk_path, &fresh);
    *catalog_lock().write() = Some(fresh.clone());
    Some(fresh)
}

async fn fetch_json_silent(client: &reqwest::Client, url: &str) -> Option<Value> {
    let resp = client.get(url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<Value>().await.ok()
}

/// Resolve effective capabilities for a configured model by merging:
/// 1. Explicit `ProviderModelEntry` capability snapshots/overrides
/// 2. Local Layer 2 public spec catalog cache (sync, zero network)
/// 3. Layer 3 built-in Rust capability registry
pub fn resolve_effective_capabilities(
    model_id: &str,
    entry: Option<&ProviderModelEntry>,
    provider_default_context: usize,
) -> ModelCapabilities {
    let builtin = model_capabilities::lookup_capabilities(model_id);
    let catalog = lookup_cached_catalog_sync(model_id);

    let known = builtin.known
        || catalog.is_some()
        || entry.is_some_and(|e| {
            e.supports_thinking.is_some()
                || e.effort_levels.as_ref().is_some_and(|v| !v.is_empty())
        });

    let base_context = catalog
        .as_ref()
        .and_then(|c| c.context_tokens)
        .unwrap_or(builtin.context_tokens);

    let configured_ctx = entry
        .and_then(|e| e.max_context_tokens)
        .unwrap_or(provider_default_context);
    let context_tokens = if configured_ctx != DEFAULT_CONTEXT_TOKENS && configured_ctx > 0 {
        configured_ctx
    } else {
        base_context
    };

    let max_output_tokens = entry
        .and_then(|e| e.max_tokens)
        .or_else(|| catalog.as_ref().and_then(|c| c.max_output_tokens))
        .or(builtin.max_output_tokens);

    let supports_thinking = entry
        .and_then(|e| e.supports_thinking)
        .or_else(|| {
            entry.and_then(|e| {
                if e.thinking_enabled || e.reasoning_effort.is_some() {
                    Some(true)
                } else {
                    None
                }
            })
        })
        .or_else(|| catalog.as_ref().and_then(|c| c.supports_thinking))
        .unwrap_or(builtin.supports_thinking);

    let effort_levels = entry
        .and_then(|e| e.effort_levels.clone())
        .filter(|v| !v.is_empty())
        .or_else(|| {
            if !builtin.effort_levels.is_empty() {
                Some(builtin.effort_levels.clone())
            } else {
                catalog.as_ref().and_then(|c| c.effort_levels.clone())
            }
        })
        .unwrap_or_else(|| {
            if supports_thinking {
                default_effort_levels_for_id(model_id)
            } else {
                Vec::new()
            }
        });

    let supports_images = entry
        .and_then(|e| e.supports_images)
        .or_else(|| catalog.as_ref().and_then(|c| c.supports_images))
        .unwrap_or(builtin.supports_images);

    let mut context_presets = if builtin.known && builtin.context_tokens == context_tokens {
        builtin.context_presets
    } else {
        build_context_presets(context_tokens)
    };
    if context_tokens > 0 && !context_presets.contains(&context_tokens) {
        context_presets.push(context_tokens);
        context_presets.sort_unstable();
        context_presets.dedup();
    }

    ModelCapabilities {
        context_tokens,
        max_output_tokens,
        supports_thinking,
        effort_levels,
        context_presets,
        supports_fast: builtin.supports_fast,
        supports_images,
        known,
        always_thinking: catalog
            .as_ref()
            .and_then(|c| c.always_thinking)
            .unwrap_or(builtin.always_thinking),
    }
}

/// Discover live models for a provider and enrich each model via the 3-layer pipeline.
pub async fn discover_provider_models(req: DiscoverModelsRequest) -> Result<DiscoverModelsResponse> {
    let started = Instant::now();
    let preset = match_preset(req.preset_id.as_deref(), &req.base_url);
    let matched_preset_id = preset.map(|p| p.id.to_string());
    let resolved_key = resolve_env_value(&req.api_key).trim().to_string();

    let discovery_mode = resolve_discovery_mode(preset, &req.base_url, req.api_mode);

    // Run provider discovery and public spec catalog load in parallel so catalog
    // enrichment adds ~0ms to wall-clock latency when cached or fast.
    let (live_result, catalog_opt) = tokio::join!(
        fetch_provider_models_live(discovery_mode, &req.base_url, &resolved_key, preset),
        load_or_fetch_public_catalog(req.refresh_catalog),
    );

    let catalog_used = catalog_opt.is_some();

    let (raw_models, discovery_source, warning) = match live_result {
        Ok(list) if !list.is_empty() => (list, "live_api".to_string(), None),
        Ok(_) => {
            if let Some(p) = preset
                && !p.recommended_models.is_empty()
            {
                let fallback = curated_raw_models(p);
                (
                    fallback,
                    "curated_fallback".to_string(),
                    Some("Provider returned an empty model list; showing recommended models instead.".to_string()),
                )
            } else {
                (Vec::new(), "live_api".to_string(), None)
            }
        }
        Err(err) => {
            // If authentication failed (401/403), surface the error directly so
            // users immediately know their API key is invalid.
            let msg = format!("{err:#}");
            if msg.contains("HTTP 401") || msg.contains("HTTP 403") {
                return Err(err);
            }
            if let Some(p) = preset
                && !p.recommended_models.is_empty()
            {
                let fallback = curated_raw_models(p);
                (
                    fallback,
                    "curated_fallback".to_string(),
                    Some(format!(
                        "Could not list models from endpoint ({msg}); showing recommended models."
                    )),
                )
            } else {
                return Err(err);
            }
        }
    };

    let recommended_ids: HashSet<String> = preset
        .map(|p| {
            p.recommended_models
                .iter()
                .map(|(id, _, _)| id.to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default();

    let mut seen = HashSet::new();
    let mut models: Vec<DiscoveredModel> = Vec::with_capacity(raw_models.len());

    for raw in raw_models {
        let dedup_key = raw.model_id.trim().to_ascii_lowercase();
        if dedup_key.is_empty() || !seen.insert(dedup_key.clone()) {
            continue;
        }
        let recommended = recommended_ids.contains(&dedup_key);
        let enriched = enrich_raw_model(raw, catalog_opt.as_ref(), recommended);
        models.push(enriched);
    }

    // Sort: chat models first -> recommended first -> alphabetical by suggested_key.
    models.sort_by(|a, b| {
        b.is_chat_model
            .cmp(&a.is_chat_model)
            .then_with(|| b.recommended.cmp(&a.recommended))
            .then_with(|| {
                a.suggested_key
                    .to_ascii_lowercase()
                    .cmp(&b.suggested_key.to_ascii_lowercase())
            })
    });

    Ok(DiscoverModelsResponse {
        models,
        matched_preset_id,
        discovery_source,
        catalog_used,
        warning,
        latency_ms: started.elapsed().as_millis() as u64,
    })
}

/// Lightweight connectivity check against a provider endpoint.
pub async fn test_provider_connection(
    base_url: &str,
    api_key: &str,
    preset_id: Option<&str>,
    api_mode: Option<ApiMode>,
) -> ConnectionTestResponse {
    let started = Instant::now();
    let preset = match_preset(preset_id, base_url);
    let resolved_key = resolve_env_value(api_key).trim().to_string();
    let mode = resolve_discovery_mode(preset, base_url, api_mode);

    match fetch_provider_models_live(mode, base_url, &resolved_key, preset).await {
        Ok(models) => ConnectionTestResponse {
            ok: true,
            latency_ms: started.elapsed().as_millis() as u64,
            model_count: Some(models.len()),
            message: format!("Connected ({} models available)", models.len()),
        },
        Err(err) => ConnectionTestResponse {
            ok: false,
            latency_ms: started.elapsed().as_millis() as u64,
            model_count: None,
            message: format!("{err:#}"),
        },
    }
}

fn resolve_discovery_mode(
    preset: Option<&'static ProviderPresetDef>,
    base_url: &str,
    api_mode: Option<ApiMode>,
) -> DiscoveryMode {
    if let Some(p) = preset {
        return p.discovery_mode;
    }
    if api_mode == Some(ApiMode::AnthropicMessages) {
        return DiscoveryMode::AnthropicModels;
    }
    let lower = base_url.to_ascii_lowercase();
    if lower.contains("openrouter.ai") {
        DiscoveryMode::OpenRouterModels
    } else if lower.contains("generativelanguage.googleapis.com") {
        DiscoveryMode::GeminiModels
    } else if lower.contains("anthropic.com") {
        DiscoveryMode::AnthropicModels
    } else if lower.contains(":11434") {
        DiscoveryMode::OllamaNative
    } else if lower.contains(":1234") {
        DiscoveryMode::LmStudioNative
    } else {
        DiscoveryMode::OpenAiModels
    }
}

fn curated_raw_models(preset: &ProviderPresetDef) -> Vec<RawProviderModel> {
    preset
        .recommended_models
        .iter()
        .map(|(model_id, _, label)| RawProviderModel {
            model_id: (*model_id).to_string(),
            display_name: Some((*label).to_string()),
            is_chat_override: Some(true),
            ..Default::default()
        })
        .collect()
}

fn enrich_raw_model(
    raw: RawProviderModel,
    catalog: Option<&CachedCatalog>,
    recommended: bool,
) -> DiscoveredModel {
    let builtin = model_capabilities::lookup_capabilities(&raw.model_id);
    let cat_entry = catalog.and_then(|cat| {
        catalog_lookup_keys(&raw.model_id)
            .into_iter()
            .find_map(|k| cat.entries.get(&k))
    });

    let has_provider_specs = raw.context_tokens.is_some()
        || raw.max_output_tokens.is_some()
        || raw.supports_thinking.is_some()
        || raw.supports_images.is_some();

    let source = if has_provider_specs {
        CapabilitySource::ProviderApi
    } else if cat_entry.is_some() {
        CapabilitySource::PublicCatalog
    } else if builtin.known {
        CapabilitySource::BuiltinRegistry
    } else {
        CapabilitySource::Fallback
    };

    let context_tokens = raw
        .context_tokens
        .or_else(|| cat_entry.and_then(|c| c.context_tokens))
        .unwrap_or(builtin.context_tokens);

    let max_output_tokens = raw
        .max_output_tokens
        .or_else(|| cat_entry.and_then(|c| c.max_output_tokens))
        .or(builtin.max_output_tokens);

    let supports_thinking = raw
        .supports_thinking
        .or_else(|| cat_entry.and_then(|c| c.supports_thinking))
        .unwrap_or(builtin.supports_thinking);

    let always_thinking = raw
        .always_thinking
        .or_else(|| cat_entry.and_then(|c| c.always_thinking))
        .unwrap_or(builtin.always_thinking);

    let effort_levels = raw
        .effort_levels
        .filter(|v| !v.is_empty())
        .or_else(|| {
            if !builtin.effort_levels.is_empty() {
                Some(builtin.effort_levels.clone())
            } else {
                cat_entry.and_then(|c| c.effort_levels.clone())
            }
        })
        .unwrap_or_else(|| {
            if supports_thinking {
                default_effort_levels_for_id(&raw.model_id)
            } else {
                Vec::new()
            }
        });

    let supports_images = raw
        .supports_images
        .or_else(|| cat_entry.and_then(|c| c.supports_images))
        .unwrap_or(builtin.supports_images);

    let suggested_key = suggest_model_key(&raw.model_id);
    let display_name = raw
        .display_name
        .filter(|s| !s.trim().is_empty())
        .or_else(|| cat_entry.and_then(|c| c.display_name.clone()))
        .unwrap_or_else(|| suggested_key.clone());

    let is_chat_model = raw
        .is_chat_override
        .unwrap_or_else(|| is_likely_chat_model(&raw.model_id));

    let mut context_presets = if builtin.known && builtin.context_tokens == context_tokens {
        builtin.context_presets
    } else {
        build_context_presets(context_tokens)
    };
    if context_tokens > 0 && !context_presets.contains(&context_tokens) {
        context_presets.push(context_tokens);
        context_presets.sort_unstable();
        context_presets.dedup();
    }

    DiscoveredModel {
        model_id: raw.model_id,
        suggested_key,
        display_name,
        owned_by: raw.owned_by,
        context_tokens,
        max_output_tokens,
        supports_thinking,
        always_thinking,
        effort_levels,
        supports_images,
        context_presets,
        is_chat_model,
        recommended,
        source,
    }
}

async fn fetch_provider_models_live(
    mode: DiscoveryMode,
    base_url: &str,
    api_key: &str,
    preset: Option<&'static ProviderPresetDef>,
) -> Result<Vec<RawProviderModel>> {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        anyhow::bail!("Base URL is required");
    }
    let client = build_http_client(DISCOVERY_TIMEOUT_SECS, is_local_url(trimmed))?;

    match mode {
        DiscoveryMode::OpenRouterModels => {
            fetch_openrouter_models(&client, trimmed, api_key).await
        }
        DiscoveryMode::GeminiModels => fetch_gemini_models(&client, trimmed, api_key).await,
        DiscoveryMode::AnthropicModels => fetch_anthropic_models(&client, trimmed, api_key).await,
        DiscoveryMode::OllamaNative => fetch_ollama_models(&client, trimmed).await,
        DiscoveryMode::LmStudioNative => fetch_lmstudio_models(&client, trimmed, api_key).await,
        DiscoveryMode::OpenAiModels => {
            let auth = preset.map(|p| p.auth_kind).unwrap_or(AuthKind::Bearer);
            fetch_openai_compat_models(&client, trimmed, api_key, auth).await
        }
    }
}

async fn send_and_parse_json(req: reqwest::RequestBuilder, label: &str) -> Result<Value> {
    let resp = req
        .send()
        .await
        .with_context(|| format!("Network error connecting to {label}"))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let snippet: String = body.chars().take(240).collect();
        anyhow::bail!("HTTP {} from {}: {}", status.as_u16(), label, snippet);
    }
    resp.json::<Value>()
        .await
        .with_context(|| format!("Invalid JSON response from {label}"))
}

async fn fetch_openrouter_models(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
) -> Result<Vec<RawProviderModel>> {
    let url = format!("{base_url}/models");
    let mut req = client.get(&url);
    if !api_key.is_empty() {
        req = req.bearer_auth(api_key);
    }
    let val = send_and_parse_json(req, &url).await?;
    let Some(data) = val.get("data").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(data.len());
    for item in data {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        let context_tokens = item
            .get("context_length")
            .and_then(Value::as_u64)
            .or_else(|| {
                item.get("top_provider")
                    .and_then(|tp| tp.get("context_length"))
                    .and_then(Value::as_u64)
            })
            .and_then(|v| usize::try_from(v).ok())
            .filter(|&v| v > 0);
        let max_output_tokens = item
            .get("top_provider")
            .and_then(|tp| tp.get("max_completion_tokens"))
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&v| v > 0);
        let supports_images = item
            .get("architecture")
            .and_then(|a| a.get("input_modalities"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("image")))
            });
        let supports_thinking = item
            .get("supported_parameters")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter().any(|v| {
                    v.as_str().is_some_and(|s| {
                        matches!(s, "reasoning" | "include_reasoning" | "reasoning_effort")
                    })
                })
            });
        out.push(RawProviderModel {
            model_id: id.to_string(),
            display_name: item.get("name").and_then(Value::as_str).map(str::to_string),
            owned_by: id.split_once('/').map(|(org, _)| org.to_string()),
            context_tokens,
            max_output_tokens,
            supports_thinking,
            always_thinking: None,
            effort_levels: None,
            supports_images,
            is_chat_override: None,
        });
    }
    Ok(out)
}

async fn fetch_gemini_models(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
) -> Result<Vec<RawProviderModel>> {
    // Prefer Google's native `/v1beta/models` endpoint which exposes exact
    // `inputTokenLimit`, `outputTokenLimit`, `thinking`, and `supportedGenerationMethods`.
    let native_base = base_url
        .trim_end_matches("/openai")
        .trim_end_matches("/v1");
    let native_url = if native_base.ends_with("/v1beta") {
        format!("{native_base}/models?pageSize=200")
    } else {
        format!("{native_base}/v1beta/models?pageSize=200")
    };

    let mut req = client.get(&native_url);
    if !api_key.is_empty() {
        req = req.header("x-goog-api-key", api_key);
    }

    match send_and_parse_json(req, &native_url).await {
        Ok(val) => {
            if let Some(arr) = val.get("models").and_then(Value::as_array) {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    let Some(raw_name) = item.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let id = raw_name.strip_prefix("models/").unwrap_or(raw_name);
                    let supports_generate = item
                        .get("supportedGenerationMethods")
                        .and_then(Value::as_array)
                        .map(|methods| {
                            methods
                                .iter()
                                .any(|m| m.as_str() == Some("generateContent"))
                        })
                        .unwrap_or(true);
                    let context_tokens = item
                        .get("inputTokenLimit")
                        .and_then(Value::as_u64)
                        .and_then(|v| usize::try_from(v).ok())
                        .filter(|&v| v > 0);
                    let max_output_tokens = item
                        .get("outputTokenLimit")
                        .and_then(Value::as_u64)
                        .and_then(|v| u32::try_from(v).ok())
                        .filter(|&v| v > 0);
                    let supports_thinking = item.get("thinking").and_then(Value::as_bool);
                    out.push(RawProviderModel {
                        model_id: id.to_string(),
                        display_name: item
                            .get("displayName")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        owned_by: Some("google".to_string()),
                        context_tokens,
                        max_output_tokens,
                        supports_thinking,
                        always_thinking: None,
                        effort_levels: None,
                        supports_images: Some(id.to_ascii_lowercase().contains("gemini")),
                        is_chat_override: Some(supports_generate && is_likely_chat_model(id)),
                    });
                }
                return Ok(out);
            }
            // Fallback to OpenAI-compat `/models` if proxy returned `{ data: [...] }`.
            fetch_openai_compat_models(client, base_url, api_key, AuthKind::Bearer).await
        }
        Err(native_err) => {
            // If user configured a reverse proxy that only implements `/v1beta/openai/models`, fall back.
            let msg = format!("{native_err:#}");
            if msg.contains("HTTP 401") || msg.contains("HTTP 403") {
                return Err(native_err);
            }
            fetch_openai_compat_models(client, base_url, api_key, AuthKind::Bearer)
                .await
                .or(Err(native_err))
        }
    }
}

async fn fetch_anthropic_models(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
) -> Result<Vec<RawProviderModel>> {
    let url = if base_url.ends_with("/v1") {
        format!("{base_url}/models?limit=100")
    } else {
        format!("{base_url}/v1/models?limit=100")
    };
    let req = client
        .get(&url)
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01");
    let val = send_and_parse_json(req, &url).await?;
    let Some(data) = val.get("data").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(data.len());
    for item in data {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        let context_tokens = item
            .get("max_input_tokens")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .filter(|&v| v > 0);
        let max_output_tokens = item
            .get("max_tokens")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&v| v > 0);
        let supports_thinking = item
            .get("capabilities")
            .and_then(|c| c.get("thinking"))
            .and_then(|t| t.get("supported"))
            .and_then(Value::as_bool);
        let supports_images = item
            .get("capabilities")
            .and_then(|c| c.get("image_input"))
            .and_then(|t| t.get("supported"))
            .and_then(Value::as_bool);
        out.push(RawProviderModel {
            model_id: id.to_string(),
            display_name: item
                .get("display_name")
                .and_then(Value::as_str)
                .map(str::to_string),
            owned_by: Some("anthropic".to_string()),
            context_tokens,
            max_output_tokens,
            supports_thinking,
            always_thinking: None,
            effort_levels: None,
            supports_images,
            is_chat_override: Some(true),
        });
    }
    Ok(out)
}

async fn fetch_ollama_models(
    client: &reqwest::Client,
    base_url: &str,
) -> Result<Vec<RawProviderModel>> {
    let root = base_url.trim_end_matches("/v1");
    let tags_url = format!("{root}/api/tags");
    let val = send_and_parse_json(client.get(&tags_url), &tags_url).await?;
    let Some(models_arr) = val.get("models").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };

    let names: Vec<String> = models_arr
        .iter()
        .filter_map(|m| m.get("name").and_then(Value::as_str).map(str::to_string))
        .collect();

    // Probe `/api/show` in bounded parallel batches to get exact context_length,
    // vision, and thinking capabilities for installed local models.
    let show_url = format!("{root}/api/show");
    let mut out = Vec::with_capacity(names.len());

    let probe_names = &names[..names.len().min(OLLAMA_SHOW_LIMIT)];
    let mut probed: HashMap<String, RawProviderModel> = HashMap::new();

    for chunk in probe_names.chunks(OLLAMA_SHOW_CONCURRENCY) {
        let futs = chunk.iter().map(|name| {
            let client = client.clone();
            let show_url = show_url.clone();
            let name = name.clone();
            async move {
                let body = serde_json::json!({ "name": name });
                let resp = client.post(&show_url).json(&body).send().await.ok()?;
                if !resp.status().is_success() {
                    return None;
                }
                let info = resp.json::<Value>().await.ok()?;
                Some((name, parse_ollama_show(&info)))
            }
        });
        for res in futures::future::join_all(futs).await.into_iter().flatten() {
            probed.insert(res.0, res.1);
        }
    }

    for name in names {
        let mut raw = probed.remove(&name).unwrap_or_default();
        raw.model_id = name.clone();
        raw.display_name = Some(name);
        raw.owned_by = Some("ollama".to_string());
        out.push(raw);
    }

    Ok(out)
}

fn parse_ollama_show(info: &Value) -> RawProviderModel {
    let mut raw = RawProviderModel::default();
    if let Some(model_info) = info.get("model_info").and_then(Value::as_object) {
        for (k, v) in model_info {
            if k.ends_with(".context_length")
                && let Some(ctx) = v.as_u64().and_then(|n| usize::try_from(n).ok())
                && ctx > 0
            {
                raw.context_tokens = Some(ctx);
                break;
            }
        }
    }
    if let Some(caps) = info.get("capabilities").and_then(Value::as_array) {
        let has_vision = caps
            .iter()
            .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("vision")));
        let has_thinking = caps
            .iter()
            .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("thinking")));
        let has_embedding = caps
            .iter()
            .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("embedding")));
        let has_completion = caps
            .iter()
            .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("completion")));
        raw.supports_images = Some(has_vision);
        raw.supports_thinking = Some(has_thinking);
        if has_embedding && !has_completion {
            raw.is_chat_override = Some(false);
        }
    }
    raw
}

async fn fetch_lmstudio_models(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
) -> Result<Vec<RawProviderModel>> {
    let root = base_url.trim_end_matches("/v1");
    let v0_url = format!("{root}/api/v0/models");
    let mut req = client.get(&v0_url);
    if !api_key.is_empty() {
        req = req.bearer_auth(api_key);
    }
    if let Ok(val) = send_and_parse_json(req, &v0_url).await
        && let Some(data) = val.get("data").and_then(Value::as_array)
    {
        let mut out = Vec::with_capacity(data.len());
        for item in data {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let model_type = item.get("type").and_then(Value::as_str).unwrap_or("");
            let is_vlm = model_type.eq_ignore_ascii_case("vlm");
            let is_embed = model_type.eq_ignore_ascii_case("embeddings");
            let context_tokens = item
                .get("loaded_context_length")
                .or_else(|| item.get("max_context_length"))
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .filter(|&v| v > 0);
            out.push(RawProviderModel {
                model_id: id.to_string(),
                display_name: None,
                owned_by: Some("lmstudio".to_string()),
                context_tokens,
                max_output_tokens: None,
                supports_thinking: None,
                always_thinking: None,
                effort_levels: None,
                supports_images: Some(is_vlm),
                is_chat_override: Some(!is_embed),
            });
        }
        return Ok(out);
    }

    fetch_openai_compat_models(client, base_url, api_key, AuthKind::Bearer).await
}

async fn fetch_openai_compat_models(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    auth: AuthKind,
) -> Result<Vec<RawProviderModel>> {
    let url = format!("{base_url}/models");
    let mut req = client.get(&url);
    match auth {
        AuthKind::AnthropicXApiKey if !api_key.is_empty() => {
            req = req
                .header("x-api-key", api_key)
                .header("anthropic-version", "2023-06-01");
        }
        AuthKind::Bearer if !api_key.is_empty() => {
            req = req.bearer_auth(api_key);
        }
        _ => {}
    }

    let val = send_and_parse_json(req, &url).await?;
    let list = val
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| val.get("models").and_then(Value::as_array))
        .or_else(|| val.as_array());

    let Some(items) = list else {
        return Ok(Vec::new());
    };

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(id) = item
            .get("id")
            .or_else(|| item.get("name"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let context_tokens = first_u64(
            item,
            &[
                "context_length",
                "context_window",
                "max_model_len",
                "max_context_length",
                "max_input_tokens",
                "input_token_limit",
            ],
        )
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&v| v > 0);
        let max_output_tokens = first_u64(
            item,
            &[
                "max_output_tokens",
                "max_completion_tokens",
                "output_token_limit",
            ],
        )
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0);
        let supports_images = item
            .get("architecture")
            .and_then(|a| a.get("input_modalities"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("image")))
            })
            .or_else(|| {
                item.get("capabilities")
                    .and_then(|c| c.get("vision"))
                    .and_then(Value::as_bool)
            });
        let supports_thinking = item
            .get("supported_parameters")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter().any(|v| {
                    v.as_str().is_some_and(|s| {
                        matches!(s, "reasoning" | "include_reasoning" | "reasoning_effort")
                    })
                })
            })
            .or_else(|| {
                item.get("capabilities")
                    .and_then(|c| c.get("reasoning").or_else(|| c.get("thinking")))
                    .and_then(Value::as_bool)
            });

        out.push(RawProviderModel {
            model_id: id.to_string(),
            display_name: item
                .get("display_name")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .filter(|s| *s != id)
                .map(str::to_string),
            owned_by: item
                .get("owned_by")
                .and_then(Value::as_str)
                .map(str::to_string),
            context_tokens,
            max_output_tokens,
            supports_thinking,
            always_thinking: None,
            effort_levels: None,
            supports_images,
            is_chat_override: None,
        });
    }
    Ok(out)
}

fn first_u64(item: &Value, keys: &[&str]) -> Option<u64> {
    for k in keys {
        if let Some(v) = item.get(*k).and_then(Value::as_u64) {
            return Some(v);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_layer_enrichment_prefers_provider_api_then_catalog_then_builtin() {
        let mut entries = HashMap::new();
        insert_catalog_entry(
            &mut entries,
            "acme/super-think-1",
            CatalogSpecEntry {
                display_name: Some("Super Think 1".into()),
                context_tokens: Some(512_000),
                max_output_tokens: Some(64_000),
                supports_thinking: Some(true),
                always_thinking: None,
                effort_levels: Some(vec!["low".into(), "high".into()]),
                supports_images: Some(true),
            },
        );
        let catalog = CachedCatalog {
            fetched_at_epoch_secs: now_epoch_secs(),
            entries,
        };

        // Layer 1 (provider API) overrides Layer 2 (catalog).
        let from_api = enrich_raw_model(
            RawProviderModel {
                model_id: "acme/super-think-1".into(),
                context_tokens: Some(1_000_000),
                ..Default::default()
            },
            Some(&catalog),
            false,
        );
        assert_eq!(from_api.context_tokens, 1_000_000);
        assert_eq!(from_api.max_output_tokens, Some(64_000));
        assert!(from_api.supports_thinking);
        assert!(from_api.supports_images);
        assert_eq!(from_api.source, CapabilitySource::ProviderApi);

        // Layer 2 (catalog) fills ID-only provider response.
        let from_catalog = enrich_raw_model(
            RawProviderModel {
                model_id: "super-think-1".into(),
                ..Default::default()
            },
            Some(&catalog),
            false,
        );
        assert_eq!(from_catalog.context_tokens, 512_000);
        assert_eq!(from_catalog.effort_levels, vec!["low", "high"]);
        assert_eq!(from_catalog.source, CapabilitySource::PublicCatalog);

        // Layer 3 (builtin) handles offline without catalog.
        let from_builtin = enrich_raw_model(
            RawProviderModel {
                model_id: "nvidia/nemotron-3.5-lightning-30b-a3b".into(),
                ..Default::default()
            },
            None,
            true,
        );
        assert_eq!(from_builtin.context_tokens, 1_000_000);
        assert!(from_builtin.supports_thinking);
        assert_eq!(from_builtin.source, CapabilitySource::BuiltinRegistry);
        assert!(from_builtin.recommended);
    }

    #[test]
    fn parse_models_dev_and_openrouter_catalog_shapes() {
        let mut map = HashMap::new();
        let md = serde_json::json!({
            "anthropic": {
                "models": {
                    "claude-sonnet-4-6": {
                        "id": "claude-sonnet-4-6",
                        "name": "Claude Sonnet 4.6",
                        "reasoning": true,
                        "modalities": { "input": ["text", "image"] },
                        "limit": { "context": 200000, "output": 64000 }
                    }
                }
            }
        });
        parse_models_dev_catalog(&md, &mut map);
        let c = map.get("claude-sonnet-4-6").expect("claude parsed");
        assert_eq!(c.context_tokens, Some(200_000));
        assert_eq!(c.max_output_tokens, Some(64_000));
        assert_eq!(c.supports_thinking, Some(true));
        assert_eq!(c.supports_images, Some(true));

        let or = serde_json::json!({
            "data": [{
                "id": "z-ai/glm-5.2:free",
                "name": "GLM 5.2",
                "context_length": 1000000,
                "top_provider": { "max_completion_tokens": 128000 },
                "architecture": { "input_modalities": ["text"] },
                "supported_parameters": ["reasoning", "temperature"]
            }]
        });
        parse_openrouter_catalog(&or, &mut map);
        let glm = map.get("glm-5.2").expect("normalized bare key");
        assert_eq!(glm.context_tokens, Some(1_000_000));
        assert_eq!(glm.max_output_tokens, Some(128_000));
        assert_eq!(glm.supports_thinking, Some(true));
        assert_eq!(glm.supports_images, Some(false));
    }

    #[test]
    fn non_chat_models_are_filtered_cleanly() {
        assert!(is_likely_chat_model("gpt-5"));
        assert!(is_likely_chat_model("nvidia/nemotron-3.5-lightning-30b-a3b"));
        assert!(is_likely_chat_model("deepseek-ai/deepseek-v4-pro"));
        assert!(!is_likely_chat_model("text-embedding-3-large"));
        assert!(!is_likely_chat_model("whisper-1"));
        assert!(!is_likely_chat_model("dall-e-3"));
        assert!(!is_likely_chat_model("nvidia/nv-embedqa-e5-v5"));
    }

    #[test]
    fn ollama_show_parser_extracts_context_and_capabilities() {
        let show = serde_json::json!({
            "model_info": {
                "qwen3.context_length": 262144
            },
            "capabilities": ["completion", "tools", "thinking", "vision"]
        });
        let raw = parse_ollama_show(&show);
        assert_eq!(raw.context_tokens, Some(262_144));
        assert_eq!(raw.supports_thinking, Some(true));
        assert_eq!(raw.supports_images, Some(true));
    }
}
