//! Built-in catalog of well-known LLM providers.
//!
//! Single source of truth for:
//! - Quick-connect UI presets (base URL, regional endpoints, API key env hints, docs URLs)
//! - Live model discovery protocol (`DiscoveryMode`)
//! - Wire-level thinking / reasoning parameter translation (`ThinkingWireStyle`)
//! - Automatic host-based matching for already-configured providers in `config.toml`
//!   (so existing user configs never need migration or renaming).

use crate::config::ApiMode;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProviderCategory {
    Official,
    Aggregator,
    China,
    Local,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AuthKind {
    Bearer,
    AnthropicXApiKey,
    None,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryMode {
    /// Standard OpenAI-compatible `GET {base_url}/models`.
    OpenAiModels,
    /// OpenRouter `GET {base_url}/models` (rich context, modalities, supported_parameters).
    OpenRouterModels,
    /// Google Gemini native `GET /v1beta/models` (inputTokenLimit, outputTokenLimit, thinking).
    GeminiModels,
    /// Anthropic `GET /v1/models` with `x-api-key` + `anthropic-version`.
    AnthropicModels,
    /// Ollama native `GET /api/tags` + `POST /api/show`.
    OllamaNative,
    /// LM Studio native `GET /api/v0/models` with fallback to `/v1/models`.
    LmStudioNative,
}

/// Wire format for sending thinking / reasoning level parameters to a provider.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingWireStyle {
    /// Standard OpenAI-compatible top-level `reasoning_effort`.
    Standard,
    /// OpenAI Responses API `reasoning: { effort, summary }`.
    OpenAiResponses,
    /// Anthropic Messages API `thinking: { type: "enabled", budget_tokens }`.
    Anthropic,
    /// OpenRouter unified `reasoning: { effort }` / `{ enabled: false }`.
    OpenRouter,
    /// NVIDIA NIM `chat_template_kwargs: { thinking, reasoning_effort }`.
    NvidiaNim,
    /// DeepSeek Chat Completions `thinking: { type: "enabled" | "disabled" }`.
    DeepSeek,
    /// Zhipu GLM / Z.AI `thinking: { type: "enabled" | "disabled" }`.
    Zhipu,
    /// Volcengine Ark `thinking: { type: "enabled" | "disabled" }` + `reasoning_effort`.
    Volcengine,
    /// Alibaba DashScope Qwen `enable_thinking` + `thinking_budget`.
    DashScope,
    /// Google Gemini OpenAI-compat `reasoning_effort` (`none`/`low`/`medium`/`high`).
    GeminiOpenAiCompat,
    /// Ollama `/v1/chat/completions` `reasoning_effort`.
    Ollama,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegionalEndpoint {
    pub id: String,
    pub label: String,
    pub base_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecommendedModel {
    pub model_id: String,
    pub key: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderPresetInfo {
    pub id: String,
    pub display_name: String,
    pub description: String,
    pub category: ProviderCategory,
    pub default_base_url: String,
    pub regional_urls: Vec<RegionalEndpoint>,
    pub default_api_mode: ApiMode,
    pub auth_kind: AuthKind,
    pub env_var_hint: String,
    pub requires_api_key: bool,
    pub discovery_mode: DiscoveryMode,
    pub thinking_wire: ThinkingWireStyle,
    pub key_url: String,
    pub docs_url: String,
    pub host_patterns: Vec<String>,
    pub recommended_models: Vec<RecommendedModel>,
}

/// Internal static definition used to construct [`ProviderPresetInfo`] without
/// runtime allocation overhead during hot-path client lookups.
pub struct ProviderPresetDef {
    pub id: &'static str,
    pub display_name: &'static str,
    pub description: &'static str,
    pub category: ProviderCategory,
    pub default_base_url: &'static str,
    pub regional_urls: &'static [(&'static str, &'static str, &'static str)],
    pub default_api_mode: ApiMode,
    pub auth_kind: AuthKind,
    pub env_var_hint: &'static str,
    pub requires_api_key: bool,
    pub discovery_mode: DiscoveryMode,
    pub thinking_wire: ThinkingWireStyle,
    pub key_url: &'static str,
    pub docs_url: &'static str,
    pub host_patterns: &'static [&'static str],
    pub recommended_models: &'static [(&'static str, &'static str, &'static str)],
}

impl ProviderPresetDef {
    pub fn to_info(&self) -> ProviderPresetInfo {
        ProviderPresetInfo {
            id: self.id.to_string(),
            display_name: self.display_name.to_string(),
            description: self.description.to_string(),
            category: self.category,
            default_base_url: self.default_base_url.to_string(),
            regional_urls: self
                .regional_urls
                .iter()
                .map(|(id, label, base_url)| RegionalEndpoint {
                    id: (*id).to_string(),
                    label: (*label).to_string(),
                    base_url: (*base_url).to_string(),
                })
                .collect(),
            default_api_mode: self.default_api_mode,
            auth_kind: self.auth_kind,
            env_var_hint: self.env_var_hint.to_string(),
            requires_api_key: self.requires_api_key,
            discovery_mode: self.discovery_mode,
            thinking_wire: self.thinking_wire,
            key_url: self.key_url.to_string(),
            docs_url: self.docs_url.to_string(),
            host_patterns: self.host_patterns.iter().map(|s| (*s).to_string()).collect(),
            recommended_models: self
                .recommended_models
                .iter()
                .map(|(model_id, key, label)| RecommendedModel {
                    model_id: (*model_id).to_string(),
                    key: (*key).to_string(),
                    label: (*label).to_string(),
                })
                .collect(),
        }
    }
}

pub const PROVIDER_PRESETS: &[ProviderPresetDef] = &[
    // ── Official International ───────────────────────────────────────
    ProviderPresetDef {
        id: "openai",
        display_name: "OpenAI",
        description: "GPT-5, o3/o4 reasoning, GPT-4.1 and GPT-4o models",
        category: ProviderCategory::Official,
        default_base_url: "https://api.openai.com/v1",
        regional_urls: &[],
        default_api_mode: ApiMode::ChatCompletions,
        auth_kind: AuthKind::Bearer,
        env_var_hint: "OPENAI_API_KEY",
        requires_api_key: true,
        discovery_mode: DiscoveryMode::OpenAiModels,
        thinking_wire: ThinkingWireStyle::OpenAiResponses,
        key_url: "https://platform.openai.com/api-keys",
        docs_url: "https://platform.openai.com/docs/models",
        host_patterns: &["api.openai.com"],
        recommended_models: &[
            ("gpt-5", "gpt-5", "GPT-5"),
            ("gpt-5-mini", "gpt-5-mini", "GPT-5 Mini"),
            ("o3", "o3", "o3"),
            ("o4-mini", "o4-mini", "o4-mini"),
            ("gpt-4.1", "gpt-4.1", "GPT-4.1"),
            ("gpt-4o", "gpt-4o", "GPT-4o"),
        ],
    },
    ProviderPresetDef {
        id: "anthropic",
        display_name: "Anthropic",
        description: "Claude Opus, Sonnet, and Haiku with native extended thinking & prompt caching",
        category: ProviderCategory::Official,
        default_base_url: "https://api.anthropic.com",
        regional_urls: &[],
        default_api_mode: ApiMode::AnthropicMessages,
        auth_kind: AuthKind::AnthropicXApiKey,
        env_var_hint: "ANTHROPIC_API_KEY",
        requires_api_key: true,
        discovery_mode: DiscoveryMode::AnthropicModels,
        thinking_wire: ThinkingWireStyle::Anthropic,
        key_url: "https://console.anthropic.com/settings/keys",
        docs_url: "https://docs.anthropic.com/en/docs/about-claude/models",
        host_patterns: &["api.anthropic.com", "anthropic.com"],
        recommended_models: &[
            ("claude-sonnet-4-5", "claude-sonnet-4-5", "Claude Sonnet 4.5"),
            ("claude-opus-4-6", "claude-opus-4-6", "Claude Opus 4.6"),
            ("claude-haiku-4-5", "claude-haiku-4-5", "Claude Haiku 4.5"),
        ],
    },
    ProviderPresetDef {
        id: "gemini",
        display_name: "Google Gemini",
        description: "Gemini 2.5 Pro / Flash with 1M+ context and native vision",
        category: ProviderCategory::Official,
        default_base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
        regional_urls: &[],
        default_api_mode: ApiMode::ChatCompletions,
        auth_kind: AuthKind::Bearer,
        env_var_hint: "GEMINI_API_KEY",
        requires_api_key: true,
        discovery_mode: DiscoveryMode::GeminiModels,
        thinking_wire: ThinkingWireStyle::GeminiOpenAiCompat,
        key_url: "https://aistudio.google.com/apikey",
        docs_url: "https://ai.google.dev/gemini-api/docs/models",
        host_patterns: &["generativelanguage.googleapis.com"],
        recommended_models: &[
            ("gemini-2.5-pro", "gemini-2.5-pro", "Gemini 2.5 Pro"),
            ("gemini-2.5-flash", "gemini-2.5-flash", "Gemini 2.5 Flash"),
        ],
    },
    ProviderPresetDef {
        id: "xai",
        display_name: "xAI (Grok)",
        description: "Grok reasoning and fast models via xAI API",
        category: ProviderCategory::Official,
        default_base_url: "https://api.x.ai/v1",
        regional_urls: &[],
        default_api_mode: ApiMode::ChatCompletions,
        auth_kind: AuthKind::Bearer,
        env_var_hint: "XAI_API_KEY",
        requires_api_key: true,
        discovery_mode: DiscoveryMode::OpenAiModels,
        thinking_wire: ThinkingWireStyle::Standard,
        key_url: "https://console.x.ai/",
        docs_url: "https://docs.x.ai/docs/models",
        host_patterns: &["api.x.ai"],
        recommended_models: &[
            ("grok-4", "grok-4", "Grok 4"),
            ("grok-3", "grok-3", "Grok 3"),
            ("grok-3-mini", "grok-3-mini", "Grok 3 Mini"),
        ],
    },
    // ── Aggregators & Inference Platforms ────────────────────────────
    ProviderPresetDef {
        id: "openrouter",
        display_name: "OpenRouter",
        description: "Unified gateway to Claude, GPT, Gemini, DeepSeek, and 300+ models with full live specs",
        category: ProviderCategory::Aggregator,
        default_base_url: "https://openrouter.ai/api/v1",
        regional_urls: &[],
        default_api_mode: ApiMode::ChatCompletions,
        auth_kind: AuthKind::Bearer,
        env_var_hint: "OPENROUTER_API_KEY",
        requires_api_key: true,
        discovery_mode: DiscoveryMode::OpenRouterModels,
        thinking_wire: ThinkingWireStyle::OpenRouter,
        key_url: "https://openrouter.ai/keys",
        docs_url: "https://openrouter.ai/models",
        host_patterns: &["openrouter.ai"],
        recommended_models: &[
            (
                "anthropic/claude-sonnet-4",
                "claude-sonnet-4",
                "Claude Sonnet 4",
            ),
            ("openai/gpt-5", "gpt-5", "GPT-5"),
            (
                "google/gemini-2.5-pro",
                "gemini-2.5-pro",
                "Gemini 2.5 Pro",
            ),
            (
                "deepseek/deepseek-r1",
                "deepseek-r1",
                "DeepSeek R1",
            ),
        ],
    },
    ProviderPresetDef {
        id: "nvidia",
        display_name: "NVIDIA NIM",
        description: "Hosted Nemotron, DeepSeek, GLM, and open-weight models on NVIDIA Build",
        category: ProviderCategory::Aggregator,
        default_base_url: "https://integrate.api.nvidia.com/v1",
        regional_urls: &[],
        default_api_mode: ApiMode::ChatCompletions,
        auth_kind: AuthKind::Bearer,
        env_var_hint: "NVIDIA_API_KEY",
        requires_api_key: true,
        discovery_mode: DiscoveryMode::OpenAiModels,
        thinking_wire: ThinkingWireStyle::NvidiaNim,
        key_url: "https://build.nvidia.com/",
        docs_url: "https://docs.api.nvidia.com/nim/reference/llm-apis",
        host_patterns: &["integrate.api.nvidia.com", "nvidia.com"],
        recommended_models: &[
            (
                "deepseek-ai/deepseek-v4-pro",
                "deepseek-v4-pro",
                "DeepSeek V4 Pro",
            ),
            (
                "deepseek-ai/deepseek-v4-flash",
                "deepseek-v4-flash",
                "DeepSeek V4 Flash",
            ),
            (
                "nvidia/nemotron-3-ultra-550b-a55b",
                "nemotron-3-ultra-550b-a55b",
                "Nemotron 3 Ultra",
            ),
            ("z-ai/glm-5.2", "glm-5.2", "GLM-5.2"),
            ("minimaxai/minimax-m3", "minimax-m3", "MiniMax M3"),
        ],
    },
    ProviderPresetDef {
        id: "groq",
        display_name: "Groq",
        description: "Ultra-low-latency inference for Llama, Qwen, and open reasoning models",
        category: ProviderCategory::Aggregator,
        default_base_url: "https://api.groq.com/openai/v1",
        regional_urls: &[],
        default_api_mode: ApiMode::ChatCompletions,
        auth_kind: AuthKind::Bearer,
        env_var_hint: "GROQ_API_KEY",
        requires_api_key: true,
        discovery_mode: DiscoveryMode::OpenAiModels,
        thinking_wire: ThinkingWireStyle::Standard,
        key_url: "https://console.groq.com/keys",
        docs_url: "https://console.groq.com/docs/models",
        host_patterns: &["api.groq.com"],
        recommended_models: &[
            (
                "llama-3.3-70b-versatile",
                "llama-3.3-70b",
                "Llama 3.3 70B",
            ),
            ("qwen/qwen3-32b", "qwen3-32b", "Qwen3 32B"),
        ],
    },
    // ── China Cloud Providers ────────────────────────────────────────
    ProviderPresetDef {
        id: "deepseek",
        display_name: "DeepSeek",
        description: "DeepSeek official API (Chat, Reasoner, V4)",
        category: ProviderCategory::China,
        default_base_url: "https://api.deepseek.com/v1",
        regional_urls: &[],
        default_api_mode: ApiMode::ChatCompletions,
        auth_kind: AuthKind::Bearer,
        env_var_hint: "DEEPSEEK_API_KEY",
        requires_api_key: true,
        discovery_mode: DiscoveryMode::OpenAiModels,
        thinking_wire: ThinkingWireStyle::DeepSeek,
        key_url: "https://platform.deepseek.com/api_keys",
        docs_url: "https://api-docs.deepseek.com/",
        host_patterns: &["api.deepseek.com", "deepseek.com"],
        recommended_models: &[
            ("deepseek-chat", "deepseek-chat", "DeepSeek Chat"),
            (
                "deepseek-reasoner",
                "deepseek-reasoner",
                "DeepSeek Reasoner",
            ),
        ],
    },
    ProviderPresetDef {
        id: "zhipu",
        display_name: "Zhipu GLM / Z.AI",
        description: "Zhipu BigModel (GLM-5.2, GLM-5, GLM-4.7)",
        category: ProviderCategory::China,
        default_base_url: "https://open.bigmodel.cn/api/paas/v4",
        regional_urls: &[
            ("cn", "China (bigmodel.cn)", "https://open.bigmodel.cn/api/paas/v4"),
            ("global", "Global (api.z.ai)", "https://api.z.ai/api/paas/v4"),
        ],
        default_api_mode: ApiMode::ChatCompletions,
        auth_kind: AuthKind::Bearer,
        env_var_hint: "ZHIPU_API_KEY",
        requires_api_key: true,
        discovery_mode: DiscoveryMode::OpenAiModels,
        thinking_wire: ThinkingWireStyle::Zhipu,
        key_url: "https://open.bigmodel.cn/usercenter/apikeys",
        docs_url: "https://docs.bigmodel.cn/cn/guide/start/model-overview",
        host_patterns: &["open.bigmodel.cn", "bigmodel.cn", "api.z.ai"],
        recommended_models: &[
            ("glm-5.2", "glm-5.2", "GLM-5.2"),
            ("glm-5", "glm-5", "GLM-5"),
            ("glm-4.7", "glm-4.7", "GLM-4.7"),
            ("glm-4.5-flash", "glm-4.5-flash", "GLM-4.5 Flash"),
        ],
    },
    ProviderPresetDef {
        id: "moonshot",
        display_name: "Moonshot / Kimi",
        description: "Kimi K3, K2.7 Code, K2.5 multimodal & reasoning models",
        category: ProviderCategory::China,
        default_base_url: "https://api.moonshot.cn/v1",
        regional_urls: &[
            ("cn", "China (moonshot.cn)", "https://api.moonshot.cn/v1"),
            ("global", "Global (moonshot.ai)", "https://api.moonshot.ai/v1"),
        ],
        default_api_mode: ApiMode::ChatCompletions,
        auth_kind: AuthKind::Bearer,
        env_var_hint: "MOONSHOT_API_KEY",
        requires_api_key: true,
        discovery_mode: DiscoveryMode::OpenAiModels,
        thinking_wire: ThinkingWireStyle::Standard,
        key_url: "https://platform.moonshot.cn/console/api-keys",
        docs_url: "https://platform.kimi.ai/docs/models",
        host_patterns: &["api.moonshot.cn", "api.moonshot.ai", "api.kimi.ai"],
        recommended_models: &[
            ("kimi-k3", "kimi-k3", "Kimi K3"),
            ("kimi-k2.7-code", "kimi-k2.7-code", "Kimi K2.7 Code"),
            ("kimi-k2.5", "kimi-k2.5", "Kimi K2.5"),
        ],
    },
    ProviderPresetDef {
        id: "volcengine",
        display_name: "Volcengine Ark",
        description: "Volcengine Ark (火山方舟) — Doubao, DeepSeek, and custom ep-* endpoints",
        category: ProviderCategory::China,
        default_base_url: "https://ark.cn-beijing.volces.com/api/v3",
        regional_urls: &[],
        default_api_mode: ApiMode::ChatCompletions,
        auth_kind: AuthKind::Bearer,
        env_var_hint: "ARK_API_KEY",
        requires_api_key: true,
        discovery_mode: DiscoveryMode::OpenAiModels,
        thinking_wire: ThinkingWireStyle::Volcengine,
        key_url: "https://console.volcengine.com/ark/region:ark+cn-beijing/apiKey",
        docs_url: "https://www.volcengine.com/docs/82379",
        host_patterns: &["volces.com", "volcengine"],
        recommended_models: &[
            ("doubao-seed-2.0-pro", "doubao-seed-2.0-pro", "Doubao Seed 2.0 Pro"),
            ("deepseek-r1-250528", "deepseek-r1", "DeepSeek R1"),
        ],
    },
    ProviderPresetDef {
        id: "dashscope",
        display_name: "Alibaba Qwen (DashScope)",
        description: "Qwen3 / Qwen-Max / Qwen-Coder via Alibaba Cloud DashScope",
        category: ProviderCategory::China,
        default_base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1",
        regional_urls: &[
            (
                "cn",
                "China (Beijing)",
                "https://dashscope.aliyuncs.com/compatible-mode/v1",
            ),
            (
                "intl",
                "International (Singapore)",
                "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
            ),
        ],
        default_api_mode: ApiMode::ChatCompletions,
        auth_kind: AuthKind::Bearer,
        env_var_hint: "DASHSCOPE_API_KEY",
        requires_api_key: true,
        discovery_mode: DiscoveryMode::OpenAiModels,
        thinking_wire: ThinkingWireStyle::DashScope,
        key_url: "https://bailian.console.aliyun.com/?apiKey=1",
        docs_url: "https://help.aliyun.com/zh/model-studio/",
        host_patterns: &["dashscope.aliyuncs.com", "dashscope-intl.aliyuncs.com"],
        recommended_models: &[
            ("qwen3-max", "qwen3-max", "Qwen3 Max"),
            ("qwen3-coder-plus", "qwen3-coder-plus", "Qwen3 Coder Plus"),
            ("qwen-plus", "qwen-plus", "Qwen Plus"),
        ],
    },
    ProviderPresetDef {
        id: "minimax",
        display_name: "MiniMax",
        description: "MiniMax M3 / M2.7 reasoning and high-speed models",
        category: ProviderCategory::China,
        default_base_url: "https://api.minimax.io/v1",
        regional_urls: &[
            ("global", "Global (minimax.io)", "https://api.minimax.io/v1"),
            ("cn", "China (minimaxi.com)", "https://api.minimaxi.com/v1"),
        ],
        default_api_mode: ApiMode::ChatCompletions,
        auth_kind: AuthKind::Bearer,
        env_var_hint: "MINIMAX_API_KEY",
        requires_api_key: true,
        discovery_mode: DiscoveryMode::OpenAiModels,
        thinking_wire: ThinkingWireStyle::Standard,
        key_url: "https://platform.minimax.io/user-center/basic-information/interface-key",
        docs_url: "https://platform.minimax.io/docs/guides/text-generation",
        host_patterns: &["api.minimax.io", "api.minimaxi.com", "minimax.chat"],
        recommended_models: &[
            ("MiniMax-M3", "minimax-m3", "MiniMax M3"),
            ("MiniMax-M2.7", "minimax-m2.7", "MiniMax M2.7"),
            (
                "MiniMax-M2.7-highspeed",
                "minimax-m2.7-highspeed",
                "MiniMax M2.7 Highspeed",
            ),
        ],
    },
    // ── Local Inference ──────────────────────────────────────────────
    ProviderPresetDef {
        id: "ollama",
        display_name: "Ollama (Local)",
        description: "Local models via Ollama — auto-detects installed models, context length, vision & thinking",
        category: ProviderCategory::Local,
        default_base_url: "http://localhost:11434/v1",
        regional_urls: &[],
        default_api_mode: ApiMode::ChatCompletions,
        auth_kind: AuthKind::None,
        env_var_hint: "",
        requires_api_key: false,
        discovery_mode: DiscoveryMode::OllamaNative,
        thinking_wire: ThinkingWireStyle::Ollama,
        key_url: "",
        docs_url: "https://ollama.com/library",
        host_patterns: &[":11434"],
        recommended_models: &[],
    },
    ProviderPresetDef {
        id: "lmstudio",
        display_name: "LM Studio (Local)",
        description: "Local models served by LM Studio — auto-detects loaded models and context window",
        category: ProviderCategory::Local,
        default_base_url: "http://localhost:1234/v1",
        regional_urls: &[],
        default_api_mode: ApiMode::ChatCompletions,
        auth_kind: AuthKind::None,
        env_var_hint: "",
        requires_api_key: false,
        discovery_mode: DiscoveryMode::LmStudioNative,
        thinking_wire: ThinkingWireStyle::Standard,
        key_url: "",
        docs_url: "https://lmstudio.ai/docs/api",
        host_patterns: &[":1234"],
        recommended_models: &[],
    },
];

/// All built-in provider presets serialized for UI/CLI consumers.
pub fn all_provider_presets() -> Vec<ProviderPresetInfo> {
    PROVIDER_PRESETS.iter().map(ProviderPresetDef::to_info).collect()
}

/// Look up a built-in preset by its canonical ID (case-insensitive).
pub fn preset_by_id(id: &str) -> Option<&'static ProviderPresetDef> {
    let needle = id.trim().to_ascii_lowercase();
    PROVIDER_PRESETS.iter().find(|p| p.id == needle)
}

/// Match a built-in preset by explicit `preset_id` first, falling back to
/// `base_url` host matching so existing user-configured providers inherit
/// discovery and wire-protocol intelligence without config migration.
pub fn match_preset(preset_id: Option<&str>, base_url: &str) -> Option<&'static ProviderPresetDef> {
    if let Some(id) = preset_id
        && !id.trim().is_empty()
        && !id.eq_ignore_ascii_case("custom")
        && let Some(found) = preset_by_id(id)
    {
        return Some(found);
    }

    let url_lower = base_url.trim().to_ascii_lowercase();
    if url_lower.is_empty() {
        return None;
    }

    PROVIDER_PRESETS.iter().find(|preset| {
        preset
            .host_patterns
            .iter()
            .any(|pattern| url_lower.contains(pattern))
    })
}

/// Returns true when `base_url` belongs to a known OpenAI-compatible
/// multi-vendor gateway/aggregator that translates vendor models (e.g.
/// `anthropic/claude-*`, `openai/o3`) over `/chat/completions`.
pub fn is_openai_compat_aggregator(preset_id: Option<&str>, base_url: &str) -> bool {
    if let Some(preset) = match_preset(preset_id, base_url) {
        return matches!(
            preset.id,
            "openrouter"
                | "nvidia"
                | "groq"
                | "volcengine"
                | "dashscope"
                | "deepseek"
                | "zhipu"
                | "moonshot"
                | "minimax"
                | "xai"
                | "gemini"
                | "ollama"
                | "lmstudio"
        );
    }
    let url = base_url.to_ascii_lowercase();
    url.contains("openrouter.ai")
        || url.contains("together.xyz")
        || url.contains("fireworks.ai")
        || url.contains("siliconflow.")
        || url.contains("nvidia.com")
        || url.contains("volces.com")
        || url.contains("dashscope")
}

/// Resolve the thinking/reasoning wire protocol for a concrete request.
pub fn resolve_thinking_wire(
    preset_id: Option<&str>,
    base_url: &str,
    api_mode: ApiMode,
) -> ThinkingWireStyle {
    match api_mode {
        ApiMode::AnthropicMessages => return ThinkingWireStyle::Anthropic,
        ApiMode::Responses => return ThinkingWireStyle::OpenAiResponses,
        ApiMode::ChatCompletions => {}
    }

    if let Some(preset) = match_preset(preset_id, base_url) {
        return match preset.thinking_wire {
            // OpenAI ChatCompletions uses top-level `reasoning_effort`, whereas
            // Responses API uses `reasoning: { effort }` (handled above).
            ThinkingWireStyle::OpenAiResponses | ThinkingWireStyle::Anthropic => {
                ThinkingWireStyle::Standard
            }
            other => other,
        };
    }

    ThinkingWireStyle::Standard
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_fifteen_unique_presets() {
        let presets = all_provider_presets();
        assert_eq!(presets.len(), 15);
        let mut ids = std::collections::HashSet::new();
        for p in &presets {
            assert!(ids.insert(p.id.clone()), "duplicate preset id: {}", p.id);
            assert!(!p.default_base_url.is_empty());
        }
    }

    #[test]
    fn match_preset_handles_existing_custom_provider_keys_by_host() {
        // User's existing provider named "nividia" still resolves to NVIDIA NIM.
        let p = match_preset(None, "https://integrate.api.nvidia.com/v1").unwrap();
        assert_eq!(p.id, "nvidia");
        assert_eq!(p.thinking_wire, ThinkingWireStyle::NvidiaNim);

        let p = match_preset(None, "https://ark.cn-beijing.volces.com/api/v3").unwrap();
        assert_eq!(p.id, "volcengine");

        let p = match_preset(None, "http://localhost:11434/v1").unwrap();
        assert_eq!(p.id, "ollama");
        assert!(!p.requires_api_key);

        assert!(match_preset(Some("custom"), "https://my-private-gateway.internal/v1").is_none());
    }

    #[test]
    fn openrouter_is_detected_as_openai_compat_aggregator() {
        assert!(is_openai_compat_aggregator(
            None,
            "https://openrouter.ai/api/v1"
        ));
        assert!(!is_openai_compat_aggregator(
            None,
            "https://api.anthropic.com"
        ));
    }
}
