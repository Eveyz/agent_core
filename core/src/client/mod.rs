pub mod providers;
pub mod resilience;
pub mod streaming;

use crate::client::resilience::{CircuitBreaker, CircuitBreakerConfig, calculate_backoff};
use crate::config::{ApiMode, ModelConfig, RuntimeOverrides};
use crate::types::{Message, Role, StreamEvent, ToolDefinition};
use anyhow::{Result, bail};
use parking_lot::Mutex;
use reqwest::Response;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

const MAX_SHARED_HTTP_POOLS: usize = 16;
const MAX_SHARED_CIRCUIT_BREAKERS: usize = 128;

static SHARED_HTTP_CLIENTS: OnceLock<Mutex<HashMap<u64, reqwest::Client>>> = OnceLock::new();
static SHARED_CIRCUIT_BREAKERS: OnceLock<Mutex<HashMap<String, Arc<CircuitBreaker>>>> =
    OnceLock::new();

fn shared_http_client(timeout_secs: u64) -> reqwest::Client {
    let pool = SHARED_HTTP_CLIENTS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(existing) = pool.lock().get(&timeout_secs).cloned() {
        return existing;
    }

    // Build outside the lock so concurrent first-time callers do not stall each other.
    let built = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs.saturating_add(30)))
        .read_timeout(Duration::from_secs(timeout_secs))
        .connect_timeout(Duration::from_secs(10))
        .pool_max_idle_per_host(64)
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_keepalive(Duration::from_secs(30))
        .no_gzip()
        .no_deflate()
        .no_brotli()
        .no_proxy()
        .build()
        .expect("failed to build http client");

    let mut guard = pool.lock();
    if let Some(existing) = guard.get(&timeout_secs).cloned() {
        return existing;
    }
    if guard.len() < MAX_SHARED_HTTP_POOLS {
        guard.insert(timeout_secs, built.clone());
    }
    built
}

fn circuit_breaker_key(base_url: &str, model_id: &str) -> String {
    format!(
        "{}|{}",
        base_url.trim_end_matches('/').to_ascii_lowercase(),
        model_id.to_ascii_lowercase()
    )
}

fn shared_circuit_breaker(base_url: &str, model_id: &str) -> Arc<CircuitBreaker> {
    let key = circuit_breaker_key(base_url, model_id);
    let registry = SHARED_CIRCUIT_BREAKERS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = registry.lock();
    if let Some(existing) = guard.get(&key) {
        return Arc::clone(existing);
    }
    if guard.len() >= MAX_SHARED_CIRCUIT_BREAKERS {
        // Prefer evicting an idle/closed entry so active tripped breakers stay effective.
        let evict_key = guard
            .iter()
            .find(|(_, cb)| cb.failure_count() == 0)
            .or_else(|| guard.iter().next())
            .map(|(k, _)| k.clone());
        if let Some(k) = evict_key {
            guard.remove(&k);
        }
    }
    let breaker = CircuitBreaker::new(CircuitBreakerConfig::default());
    guard.insert(key, Arc::clone(&breaker));
    breaker
}

/// Cache hints handed to the client so it can (a) emit cache telemetry for
/// verification and (b) attach provider-specific cache markers
/// (e.g. Anthropic `cache_control`). Computed by `ContextEngine::cache_hint()`
/// and copied into this lightweight, dependency-free struct to avoid coupling
/// the client module to the context module.
#[derive(Debug, Clone)]
pub struct ClientCacheHint {
    pub stable_prefix_tokens: usize,
    pub can_reuse_cache: bool,
    pub strategy: &'static str,
    /// System + conversation history tokens that form a stable prefix
    /// (excludes the per-turn context injection that changes every turn).
    pub cacheable_prefix_tokens: usize,
    /// Milliseconds since the last turn (0 = first turn).
    pub last_turn_elapsed_ms: u64,
    /// True when the idle gap likely exceeds the provider's KV cache TTL.
    pub expected_cold_miss: bool,
    /// Stable per-session routing key (used for OpenAI `prompt_cache_key`).
    pub cache_key: Option<String>,
}

pub struct OpenAIClient {
    http: reqwest::Client,
    pub(crate) model: ModelConfig,
    pub(crate) overrides: RuntimeOverrides,
    circuit_breaker: Arc<CircuitBreaker>,
    fallback_client: Option<Box<OpenAIClient>>,
}

impl OpenAIClient {
    pub fn new(model: ModelConfig) -> Self {
        Self::with_fallback(model, None)
    }

    pub fn with_fallback(mut model: ModelConfig, fallback: Option<OpenAIClient>) -> Self {
        // Resolve `${VAR}` env-var references at the point of use. This keeps the
        // on-disk Config holding the `${VAR}` reference (so save()/get_config
        // never leak the plaintext secret) while the running client still gets
        // the real key for bearer_auth.
        model.api_key = crate::config::resolve_env_value(&model.api_key);
        let http = Self::build_http_client(model.request_timeout_secs);
        let circuit_breaker = shared_circuit_breaker(&model.base_url, &model.model_id);
        Self {
            http,
            model,
            overrides: RuntimeOverrides {
                temperature: None,
                max_tokens: None,
            },
            circuit_breaker,
            fallback_client: fallback.map(Box::new),
        }
    }

    /// Reconfigure model without destroying the shared HTTP connection pool.
    pub fn switch_model(&mut self, mut model: ModelConfig) {
        // Resolve `${VAR}` references here too (mirrors with_fallback) so a
        // model switched at runtime from an on-disk Config still gets the real key.
        model.api_key = crate::config::resolve_env_value(&model.api_key);
        let new_timeout = Duration::from_secs(model.request_timeout_secs);
        let old_timeout = Duration::from_secs(self.model.request_timeout_secs);
        if new_timeout != old_timeout {
            self.http = Self::build_http_client(model.request_timeout_secs);
        }
        if circuit_breaker_key(&model.base_url, &model.model_id)
            != circuit_breaker_key(&self.model.base_url, &self.model.model_id)
        {
            self.circuit_breaker = shared_circuit_breaker(&model.base_url, &model.model_id);
        }
        self.model = model;
    }

    fn build_http_client(timeout_secs: u64) -> reqwest::Client {
        shared_http_client(timeout_secs)
    }

    pub fn set_temperature(&mut self, temp: f64) {
        self.overrides.temperature = Some(temp);
    }

    pub fn set_max_tokens(&mut self, max: u32) {
        self.overrides.max_tokens = Some(max);
    }

    fn build_request_body(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        stream: bool,
        cache_hint: Option<ClientCacheHint>,
        required_tool: Option<&str>,
    ) -> Value {
        let api_mode = self.model.resolved_api_mode();
        let temperature = self.overrides.temperature.or(self.model.temperature);
        let max_tokens = self.overrides.max_tokens.or(self.model.max_tokens);

        let mut body = providers::build_provider_body_with_base_url(
            api_mode,
            Some(&self.model.base_url),
            &self.model.model_id,
            messages,
            tools,
            stream,
            temperature,
            max_tokens,
            self.model.thinking_enabled,
            self.model.reasoning_effort.as_deref(),
            self.model.supports_images(),
        );
        providers::apply_required_tool_choice(&mut body, api_mode, required_tool);

        // NVIDIA's API gateway wraps DeepSeek models behind a chat_template_kwargs
        // translation layer.  Sending top-level `thinking` / `reasoning_effort`
        // produces a 400 — they must live inside `chat_template_kwargs`.
        // Only applies to Chat Completions wire format.
        if api_mode == ApiMode::ChatCompletions {
            let is_nvidia = self.model.base_url.contains("nvidia.com");
            if is_nvidia {
                let mut ctk = serde_json::Map::new();
                if let Some(ref effort) = self.model.reasoning_effort {
                    ctk.insert("reasoning_effort".to_string(), serde_json::json!(effort));
                }
                if self.model.thinking_enabled {
                    ctk.insert("thinking".to_string(), serde_json::json!(true));
                }
                if !ctk.is_empty() {
                    body["chat_template_kwargs"] = serde_json::Value::Object(ctk);
                    body.as_object_mut().map(|o| {
                        o.remove("thinking");
                        o.remove("reasoning_effort");
                    });
                }
            } else {
                if let Some(effort) = &self.model.reasoning_effort {
                    body["reasoning_effort"] = serde_json::json!(effort);
                }
                if self.model.thinking_enabled
                    && supports_chat_completions_thinking_object(
                        &self.model.base_url,
                        &self.model.model_id,
                    )
                {
                    body["thinking"] = serde_json::json!({
                        "type": "enabled"
                    });
                }
            }
        }

        // ── KV cache hint wiring ────────────────────────────────────
        if let Some(hint) = cache_hint {
            tracing::info!(
                target: "kv_cache",
                provider = %self.model.base_url,
                api_mode = ?api_mode,
                stable_prefix_tokens = hint.stable_prefix_tokens,
                cacheable_prefix_tokens = hint.cacheable_prefix_tokens,
                last_turn_elapsed_ms = hint.last_turn_elapsed_ms,
                expected_cold_miss = hint.expected_cold_miss,
                strategy = hint.strategy,
                can_reuse = hint.can_reuse_cache,
                "KV cache hint for this request"
            );

            if api_mode == ApiMode::AnthropicMessages
                && hint.can_reuse_cache
                && hint.strategy != "none"
            {
                let has_trailing_system = has_trailing_non_leading_system(messages);
                inject_anthropic_cache_breakpoints(
                    &mut body,
                    has_trailing_system,
                    self.model.prompt_cache_ttl.as_deref(),
                );
            } else if api_mode == ApiMode::ChatCompletions {
                let base_lower = self.model.base_url.to_ascii_lowercase();
                let model_lower = self.model.model_id.to_ascii_lowercase();
                let is_anthropic_compat = base_lower.contains("anthropic.com")
                    || base_lower.contains("api.anthropic");
                let is_openrouter_cacheable = base_lower.contains("openrouter.ai")
                    && (model_lower.starts_with("anthropic/")
                        || model_lower.starts_with("google/gemini"));
                if (is_anthropic_compat || is_openrouter_cacheable)
                    && hint.can_reuse_cache
                    && hint.strategy != "none"
                {
                    inject_chat_completions_cache_breakpoints(
                        &mut body,
                        is_openrouter_cacheable,
                        self.model.prompt_cache_ttl.as_deref(),
                    );
                }
                if base_lower.contains("api.openai.com")
                    && let Some(ref key) = hint.cache_key
                    && !key.is_empty()
                {
                    body["prompt_cache_key"] = serde_json::json!(normalize_prompt_cache_key(key));
                }
            } else if api_mode == ApiMode::Responses {
                let base_lower = self.model.base_url.to_ascii_lowercase();
                if base_lower.contains("api.openai.com")
                    && let Some(ref key) = hint.cache_key
                    && !key.is_empty()
                {
                    body["prompt_cache_key"] = serde_json::json!(normalize_prompt_cache_key(key));
                }
            }
        }

        body
    }

    pub async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> Result<(String, Vec<crate::types::ToolCall>)> {
        self.chat_completion_with_hint(messages, tools, None).await
    }

    /// Like [`chat_completion`](Self::chat_completion) but carries the KV cache
    /// hint so the client can emit cache telemetry and attach provider-specific
    /// cache markers.
    pub async fn chat_completion_with_hint(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        cache_hint: Option<ClientCacheHint>,
    ) -> Result<(String, Vec<crate::types::ToolCall>)> {
        let (resp, api_mode, _model_id) = self
            .send_with_retry(messages, tools, false, cache_hint, None)
            .await?;
        let data: Value = resp.json().await?;
        parse_chat_completion_response(api_mode, &data)
    }

    pub async fn chat_completion_stream(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> Result<impl futures::Stream<Item = Result<StreamEvent>>> {
        self.chat_completion_stream_with_hint(messages, tools, None)
            .await
    }

    /// Like [`chat_completion_stream`](Self::chat_completion_stream) but carries
    /// the KV cache hint (see [`chat_completion_with_hint`]).
    pub async fn chat_completion_stream_with_hint(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        cache_hint: Option<ClientCacheHint>,
    ) -> Result<impl futures::Stream<Item = Result<StreamEvent>>> {
        self.chat_completion_stream_with_hint_and_required_tool(messages, tools, cache_hint, None)
            .await
    }

    /// Stream a completion while requiring the provider to call one named
    /// tool. Existing callers remain on automatic tool selection.
    pub async fn chat_completion_stream_with_hint_and_required_tool(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        cache_hint: Option<ClientCacheHint>,
        required_tool: Option<&str>,
    ) -> Result<impl futures::Stream<Item = Result<StreamEvent>>> {
        let request_t0 = std::time::Instant::now();
        let (resp, _api_mode, model_id) = self
            .send_with_retry(messages, tools, true, cache_hint, required_tool)
            .await?;
        let network_ms = request_t0.elapsed().as_millis() as u64;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("(none)");
        // info: one line per request — useful in prod for provider TTFB.
        tracing::info!(
            %status,
            content_type = %ct,
            network_ms,
            http_ms = request_t0.elapsed().as_millis() as u64,
            model = %model_id,
            "LATENCY: LLM stream HTTP ready"
        );
        if !ct.starts_with("text/event-stream") {
            tracing::warn!(%status, %ct, "unexpected content-type for SSE stream");
        }
        Ok(streaming::SseParser::parse_stream(resp))
    }

    async fn send_with_retry<'a>(
        &'a self,
        messages: &[Message],
        tools: &[ToolDefinition],
        stream: bool,
        cache_hint: Option<ClientCacheHint>,
        required_tool: Option<&str>,
    ) -> Result<(Response, ApiMode, &'a str)> {
        const MAX_ATTEMPTS: usize = 3;
        let base_delay = Duration::from_millis(500);
        let max_delay = Duration::from_secs(60);

        let mut current_client = self;

        loop {
            // Circuit breaker check — pause requests after repeated provider failures
            // so we don't hammer a dead endpoint. Fall back to the next model if set.
            if let Err(msg) = current_client.circuit_breaker.acquire_permit() {
                if let Some(ref fallback) = current_client.fallback_client {
                    tracing::warn!(
                        "Circuit breaker open for model {}: {}, falling back to {}",
                        current_client.model.model_id,
                        msg,
                        fallback.model.model_id
                    );
                    current_client = fallback.as_ref();
                    continue;
                }
                bail!("{}", msg);
            }

            // Rebuild request body, endpoint, and auth headers for `current_client`
            // so fallbacks never send the primary model's id/wire-format to a
            // different provider endpoint.
            let api_mode = current_client.model.resolved_api_mode();
            let body = current_client.build_request_body(
                messages,
                tools,
                stream,
                cache_hint.clone(),
                required_tool,
            );
            let url = providers::endpoint_for(api_mode, &current_client.model.base_url);

            let mut final_error: Option<anyhow::Error> = None;
            let mut non_retryable_client_error = false;

            for attempt in 1..=MAX_ATTEMPTS {
                let mut req = current_client.http.post(&url).json(&body);

                // Anthropic Messages uses x-api-key + version header, not Bearer.
                if api_mode == ApiMode::AnthropicMessages {
                    req = req
                        .header("x-api-key", &current_client.model.api_key)
                        .header("anthropic-version", "2023-06-01");
                } else {
                    req = req.bearer_auth(&current_client.model.api_key);
                }

                match req.send().await {
                    Ok(r) if r.status().is_success() => {
                        current_client.circuit_breaker.record_success();
                        return Ok((r, api_mode, &current_client.model.model_id));
                    }
                    Ok(r) if r.status().as_u16() == 429 => {
                        if attempt >= MAX_ATTEMPTS {
                            final_error = Some(anyhow::anyhow!(
                                "The AI model service is rate-limiting requests right now (HTTP 429). I retried several times but it is still busy — please wait a moment and try again."
                            ));
                            break;
                        }

                        let retry_after = r
                            .headers()
                            .get("retry-after")
                            .and_then(|v| v.to_str().ok())
                            .and_then(|v| v.parse::<u64>().ok())
                            .map(Duration::from_secs);

                        let delay = retry_after.unwrap_or_else(|| {
                            calculate_backoff(attempt as u32, base_delay, max_delay)
                        });
                        tracing::warn!(
                            "Model {} 429 rate limited, attempt {}/{}, retrying in {:?}",
                            current_client.model.model_id,
                            attempt,
                            MAX_ATTEMPTS,
                            delay
                        );
                        tokio::time::sleep(delay).await;
                    }
                    Ok(r) if r.status().is_server_error() => {
                        if attempt >= MAX_ATTEMPTS {
                            final_error = Some(anyhow::anyhow!(
                                "The AI model service is temporarily unavailable (it returned a {} error). I retried several times but it is still not responding — this is usually a brief overload on the provider's side, so please try again in a minute.",
                                r.status()
                            ));
                            break;
                        }
                        let delay = calculate_backoff(attempt as u32, base_delay, max_delay);
                        tracing::warn!(
                            "Model {} server error {}, attempt {}/{}, retrying in {:?}",
                            current_client.model.model_id,
                            r.status(),
                            attempt,
                            MAX_ATTEMPTS,
                            delay
                        );
                        tokio::time::sleep(delay).await;
                    }
                    Ok(r) => {
                        let status = r.status();
                        let status_code = status.as_u16();
                        let body_text = r.text().await.unwrap_or_default();
                        // Trim the provider's raw error body so it stays readable in the UI.
                        let detail = if body_text.len() > 300 {
                            format!(
                                "{}…",
                                &body_text[..crate::util::floor_char_boundary(&body_text, 300)]
                            )
                        } else {
                            body_text
                        };
                        final_error = Some(anyhow::anyhow!(
                            "The AI model service rejected the request (HTTP {}). This is usually a configuration problem — e.g. an invalid API key, model name, or request parameter. Details: {}",
                            status,
                            detail
                        ));
                        non_retryable_client_error =
                            matches!(status_code, 400 | 401 | 403 | 404 | 422)
                                || status.is_client_error();
                        break;
                    }
                    Err(e) => {
                        if attempt >= MAX_ATTEMPTS {
                            final_error = Some(anyhow::anyhow!(
                                "I couldn't reach the AI model service (a network error occurred: {}). I retried several times without success. Please check your internet connection and the provider's status, then try again.",
                                e
                            ));
                            break;
                        }
                        let delay = calculate_backoff(attempt as u32, base_delay, max_delay);
                        tracing::warn!(
                            "Model {} network error: {}, attempt {}/{}, retrying in {:?}",
                            current_client.model.model_id,
                            e,
                            attempt,
                            MAX_ATTEMPTS,
                            delay
                        );
                        tokio::time::sleep(delay).await;
                    }
                }
            }

            // Record one circuit-breaker failure per failed send_with_retry attempt group,
            // never on each internal retry attempt.
            current_client.circuit_breaker.record_failure();

            if non_retryable_client_error {
                if let Some(e) = final_error {
                    return Err(e);
                }
                bail!("Non-retryable client error");
            }

            // Exhausted transient retries — try fallback if configured.
            if let Some(ref fallback) = current_client.fallback_client {
                tracing::warn!(
                    "Model {} exhausted retries or failed, falling back to {}",
                    current_client.model.model_id,
                    fallback.model.model_id
                );
                current_client = fallback.as_ref();
                continue;
            }

            if let Some(e) = final_error {
                return Err(e);
            }
            bail!("Max retries exceeded");
        }
    }
}

fn supports_chat_completions_thinking_object(base_url: &str, model_id: &str) -> bool {
    let url = base_url.to_lowercase();
    let model = model_id.to_lowercase();
    if url.contains("api.openai.com")
        || url.contains("generativelanguage.googleapis.com")
        || url.contains("openrouter.ai")
    {
        return false;
    }
    url.contains("deepseek.com")
        || url.contains("volces.com")
        || url.contains("volcengine")
        || url.contains("bigmodel.cn")
        || url.contains("zhipu")
        || url.contains("z.ai")
        || url.contains("anthropic")
        || model.contains("deepseek")
        || model.contains("glm")
        || model.contains("claude")
}

fn has_trailing_non_leading_system(messages: &[Message]) -> bool {
    let seen_non_system = messages.iter().any(|m| m.role != Role::System);
    seen_non_system
        && messages
            .last()
            .is_some_and(|m| m.role == Role::System && m.content.as_deref().is_some_and(|c| !c.is_empty()))
}

fn is_context_injection_block(block: &Value) -> bool {
    block.get("type").and_then(|t| t.as_str()) == Some("text")
        && block
            .get("text")
            .and_then(|t| t.as_str())
            .is_some_and(|t| {
                let trimmed = t.trim();
                trimmed.starts_with("<context_injection>")
                    && trimmed.ends_with("</context_injection>")
            })
}

fn normalize_prompt_cache_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() <= 64 {
        trimmed.to_string()
    } else {
        trimmed[..crate::util::floor_char_boundary(trimmed, 64)].to_string()
    }
}

fn cache_control_value(ttl: Option<&str>) -> Value {
    if ttl.is_some_and(|t| t.eq_ignore_ascii_case("1h")) {
        serde_json::json!({ "type": "ephemeral", "ttl": "1h" })
    } else {
        serde_json::json!({ "type": "ephemeral" })
    }
}

fn inject_chat_completions_cache_breakpoints(
    body: &mut Value,
    mark_history_turn: bool,
    ttl: Option<&str>,
) {
    let Some(msgs) = body.get_mut("messages").and_then(|m| m.as_array_mut()) else {
        return;
    };
    let cc = cache_control_value(ttl);

    // (1) Leading frozen system prompt block.
    if let Some(first) = msgs.first_mut()
        && first.get("role").and_then(|r| r.as_str()) == Some("system")
    {
        attach_ephemeral_cache_control_to_message(first, &cc);
    }

    if !mark_history_turn {
        return;
    }

    // (2) For OpenRouter Claude/Gemini routes, place a breakpoint on the latest
    //     non-empty conversation message (`user`, `tool`, or `assistant`) before
    //     any trailing volatile `<context_injection>` system message so both
    //     multi-turn history AND multi-step ReAct tool loops hit KV cache.
    for msg in msgs.iter_mut().skip(1).rev() {
        let role = msg.get("role").and_then(|r| r.as_str());
        if role == Some("system") {
            continue;
        }
        if attach_ephemeral_cache_control_to_message(msg, &cc) {
            return;
        }
    }
}

fn attach_ephemeral_cache_control_to_message(msg: &mut Value, cc: &Value) -> bool {
    match msg.get_mut("content") {
        Some(Value::String(text)) if !text.is_empty() => {
            let owned = text.clone();
            msg["content"] = serde_json::json!([
                {
                    "type": "text",
                    "text": owned,
                    "cache_control": cc.clone()
                }
            ]);
            true
        }
        Some(Value::Array(parts)) => {
            for part in parts.iter_mut().rev() {
                if part.get("type").and_then(|t| t.as_str()) == Some("text") {
                    part["cache_control"] = cc.clone();
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

fn inject_anthropic_cache_breakpoints(
    body: &mut Value,
    has_trailing_system: bool,
    ttl: Option<&str>,
) {
    let cc = cache_control_value(ttl);
    // (1) Last tool definition (if non-empty).
    if let Some(tools) = body.get_mut("tools").and_then(|t| t.as_array_mut())
        && let Some(last_tool) = tools.last_mut()
    {
        last_tool["cache_control"] = cc.clone();
    }

    // (2) Static system prompt block.
    if let Some(sys) = body.get_mut("system") {
        if let Some(text) = sys.as_str()
            && !text.is_empty()
        {
            *sys = serde_json::json!([
                {
                    "type": "text",
                    "text": text,
                    "cache_control": cc.clone()
                }
            ]);
        } else if let Some(blocks) = sys.as_array_mut()
            && let Some(last_block) = blocks.last_mut()
        {
            last_block["cache_control"] = cc.clone();
        }
    }

    // (3) Last non-thinking content block of the last historical message
    //     before any trailing volatile <context_injection> text block.
    let Some(msgs) = body.get_mut("messages").and_then(|m| m.as_array_mut()) else {
        return;
    };

    let msg_count = msgs.len();
    for (rev_msg_idx, msg) in msgs.iter_mut().rev().enumerate() {
        let is_last_msg = rev_msg_idx == 0 && msg_count > 0;
        match msg.get_mut("content") {
            Some(Value::Array(blocks)) => {
                let block_count = blocks.len();
                for (rev_block_idx, block) in blocks.iter_mut().rev().enumerate() {
                    let is_very_last_block = is_last_msg && rev_block_idx == 0 && block_count > 0;
                    if is_very_last_block && (has_trailing_system || is_context_injection_block(block))
                    {
                        continue;
                    }
                    if is_last_msg && is_context_injection_block(block) {
                        continue;
                    }
                    let block_type = block.get("type").and_then(|t| t.as_str());
                    if matches!(block_type, Some("thinking" | "redacted_thinking")) {
                        continue;
                    }
                    block["cache_control"] = cc.clone();
                    return;
                }
            }
            Some(Value::String(text)) => {
                let trimmed = text.trim();
                let is_injection = is_last_msg
                    && (has_trailing_system
                        || (trimmed.starts_with("<context_injection>")
                            && trimmed.ends_with("</context_injection>")));
                if !text.is_empty() && !is_injection {
                    let text_owned = text.clone();
                    msg["content"] = serde_json::json!([
                        {
                            "type": "text",
                            "text": text_owned,
                            "cache_control": cc.clone()
                        }
                    ]);
                    return;
                }
            }
            _ => {}
        }
    }
}

fn parse_chat_completion_response(
    api_mode: ApiMode,
    data: &Value,
) -> Result<(String, Vec<crate::types::ToolCall>)> {
    let (content, mut tool_calls) = match api_mode {
        ApiMode::ChatCompletions => {
            let choice = data["choices"][0]
                .as_object()
                .bail_if_none("no choices in response")?;
            let message = &choice["message"];
            let content = message["content"].as_str().unwrap_or("").to_string();
            let tool_calls: Vec<crate::types::ToolCall> = if message["tool_calls"].is_array() {
                serde_json::from_value(message["tool_calls"].clone())?
            } else {
                vec![]
            };
            (content, tool_calls)
        }
        ApiMode::AnthropicMessages => {
            let blocks = data["content"]
                .as_array()
                .bail_if_none("no content blocks in Anthropic response")?;
            let mut text = String::new();
            let mut tool_calls = Vec::new();
            for block in blocks {
                match block["type"].as_str() {
                    Some("text") => {
                        if let Some(t) = block["text"].as_str() {
                            text.push_str(t);
                        }
                    }
                    Some("tool_use") => {
                        if let Some(name) = block["name"].as_str() {
                            let arguments = if let Some(input) = block.get("input")
                                && !input.is_null()
                            {
                                serde_json::to_string(input).unwrap_or_else(|_| "{}".to_string())
                            } else {
                                "{}".to_string()
                            };
                            tool_calls.push(crate::types::ToolCall {
                                id: block["id"].as_str().unwrap_or("").to_string(),
                                call_type: "function".to_string(),
                                function: crate::types::FunctionCall {
                                    name: name.to_string(),
                                    arguments,
                                },
                            });
                        }
                    }
                    _ => {}
                }
            }
            (text, tool_calls)
        }
        ApiMode::Responses => {
            let output_text = data["output_text"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let output_items = data["output"].as_array();
            if output_text.is_none() && output_items.is_none() {
                bail!("no output in Responses response");
            }
            let mut extracted_text = String::new();
            let mut tool_calls = Vec::new();
            if let Some(items) = output_items {
                for item in items {
                    match item["type"].as_str() {
                        Some("message") => {
                            if let Some(parts) = item["content"].as_array() {
                                for part in parts {
                                    if matches!(
                                        part["type"].as_str(),
                                        Some("output_text") | Some("text") | None
                                    ) && let Some(t) = part["text"].as_str()
                                    {
                                        extracted_text.push_str(t);
                                    }
                                }
                            }
                        }
                        Some("function_call") => {
                            if let Some(name) = item["name"].as_str() {
                                let id = item["call_id"]
                                    .as_str()
                                    .or_else(|| item["id"].as_str())
                                    .unwrap_or("")
                                    .to_string();
                                let arguments =
                                    item["arguments"].as_str().unwrap_or("{}").to_string();
                                tool_calls.push(crate::types::ToolCall {
                                    id,
                                    call_type: "function".to_string(),
                                    function: crate::types::FunctionCall {
                                        name: name.to_string(),
                                        arguments,
                                    },
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            (output_text.unwrap_or(extracted_text), tool_calls)
        }
    };

    let mut seen = std::collections::HashSet::new();
    for (i, tc) in tool_calls.iter_mut().enumerate() {
        if tc.id.is_empty() {
            tc.id = format!("call_{}", uuid::Uuid::new_v4());
        }
        while !seen.insert(tc.id.clone()) {
            tc.id = format!("{}_{}", tc.id, i);
        }
    }

    Ok((content, tool_calls))
}

trait OptionExt<T> {
    fn bail_if_none(self, msg: &str) -> Result<T>;
}

impl<T> OptionExt<T> for Option<T> {
    fn bail_if_none(self, msg: &str) -> Result<T> {
        self.ok_or_else(|| anyhow::anyhow!("{msg}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::resilience::CircuitState;
    use crate::types::FunctionSchema;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn test_cache_hint() -> ClientCacheHint {
        ClientCacheHint {
            stable_prefix_tokens: 500,
            can_reuse_cache: true,
            strategy: "full",
            cacheable_prefix_tokens: 900,
            last_turn_elapsed_ms: 0,
            expected_cold_miss: false,
            cache_key: Some("session-123".to_string()),
        }
    }

    fn sample_tool() -> ToolDefinition {
        ToolDefinition {
            tool_type: "function".to_string(),
            function: FunctionSchema {
                name: "read_file".to_string(),
                description: "Read a file".to_string(),
                parameters: serde_json::json!({"type": "object"}),
            },
        }
    }

    #[test]
    fn anthropic_cache_breakpoints_placed_on_tools_system_and_pre_injection_history() {
        let mut model = ModelConfig::default();
        model.base_url = "https://api.anthropic.com".to_string();
        model.model_id = "claude-sonnet-4".to_string();
        let client = OpenAIClient::new(model);

        let msgs = vec![
            Message::system("Frozen system prompt"),
            Message::user("first question"),
            Message::assistant("first answer"),
            Message::user("second question"),
            Message::system("<context_injection>\nCurrent Time: 10:00\n</context_injection>"),
        ];

        let body = client.build_request_body(
            &msgs,
            &[sample_tool()],
            true,
            Some(test_cache_hint()),
            None,
        );

        // (1) Last tool gets cache_control.
        assert_eq!(
            body["tools"][0]["cache_control"],
            serde_json::json!({ "type": "ephemeral" })
        );
        // (2) Static system prompt becomes block with cache_control and excludes <context_injection>.
        let sys = body["system"].as_array().unwrap();
        assert_eq!(sys.len(), 1);
        assert_eq!(sys[0]["text"], "Frozen system prompt");
        assert_eq!(
            sys[0]["cache_control"],
            serde_json::json!({ "type": "ephemeral" })
        );

        // (3) Pre-injection historical block ("second question") gets cache_control,
        // while trailing <context_injection> does NOT.
        let api_msgs = body["messages"].as_array().unwrap();
        let last_user_blocks = api_msgs.last().unwrap()["content"].as_array().unwrap();
        assert_eq!(last_user_blocks.len(), 2);
        assert_eq!(last_user_blocks[0]["text"], "second question");
        assert_eq!(
            last_user_blocks[0]["cache_control"],
            serde_json::json!({ "type": "ephemeral" })
        );
        assert!(
            last_user_blocks[1]["text"]
                .as_str()
                .unwrap()
                .contains("<context_injection>")
        );
        assert!(last_user_blocks[1].get("cache_control").is_none());
    }

    #[test]
    fn anthropic_cache_breakpoint_steps_back_when_injection_is_standalone_trailing_user() {
        let mut model = ModelConfig::default();
        model.base_url = "https://api.anthropic.com".to_string();
        model.model_id = "claude-sonnet-4".to_string();
        let client = OpenAIClient::new(model);

        let msgs = vec![
            Message::system("Frozen system prompt"),
            Message::user("q1"),
            Message::assistant("a1"),
            Message::system("<context_injection>\nenv\n</context_injection>"),
        ];

        let body = client.build_request_body(&msgs, &[], true, Some(test_cache_hint()), None);
        let api_msgs = body["messages"].as_array().unwrap();
        assert_eq!(api_msgs.len(), 3);
        assert_eq!(
            api_msgs[1]["content"][0]["cache_control"],
            serde_json::json!({ "type": "ephemeral" })
        );
        assert!(api_msgs[2]["content"][0].get("cache_control").is_none());
    }

    #[test]
    fn chat_completions_anthropic_cache_control_only_marks_leading_system() {
        let mut model = ModelConfig::default();
        model.base_url = "https://api.anthropic.com".to_string();
        model.model_id = "claude-compat".to_string();
        model.api_mode = Some(ApiMode::ChatCompletions);
        let client = OpenAIClient::new(model);

        let msgs = vec![
            Message::system("Frozen system"),
            Message::user("hello"),
            Message::system("<context_injection>\nCurrent Time: 10:00\n</context_injection>"),
        ];
        let body = client.build_request_body(&msgs, &[], true, Some(test_cache_hint()), None);
        let api_msgs = body["messages"].as_array().unwrap();
        assert!(api_msgs[0]["content"].is_array());
        assert_eq!(
            api_msgs[0]["content"][0]["cache_control"],
            serde_json::json!({ "type": "ephemeral" })
        );
        assert!(api_msgs[2]["content"].is_string());
    }

    #[test]
    fn chat_completions_openrouter_claude_and_gemini_get_system_and_history_breakpoints() {
        for model_id in ["anthropic/claude-sonnet-4", "google/gemini-2.5-pro"] {
            let mut model = ModelConfig::default();
            model.base_url = "https://openrouter.ai/api/v1".to_string();
            model.model_id = model_id.to_string();
            model.api_mode = Some(ApiMode::ChatCompletions);
            let client = OpenAIClient::new(model);

            let msgs = vec![
                Message::system("Frozen system"),
                Message::user("first question"),
                Message::assistant("first answer"),
                Message::user("follow-up question"),
                Message::system("<context_injection>\nCurrent Time: 10:00\n</context_injection>"),
            ];
            let body = client.build_request_body(&msgs, &[], true, Some(test_cache_hint()), None);
            let api_msgs = body["messages"].as_array().unwrap();
            assert_eq!(
                api_msgs[0]["content"][0]["cache_control"],
                serde_json::json!({ "type": "ephemeral" })
            );
            assert_eq!(
                api_msgs[3]["content"][0]["cache_control"],
                serde_json::json!({ "type": "ephemeral" })
            );
            // Trailing dynamic context_injection remains uncached plain string.
            assert!(api_msgs[4]["content"].is_string());
        }

        // Non-Claude/Gemini models on OpenRouter must not receive cache_control blocks.
        let mut nemotron = ModelConfig::default();
        nemotron.base_url = "https://openrouter.ai/api/v1".to_string();
        nemotron.model_id = "nvidia/nemotron-3-ultra-550b-a55b:free".to_string();
        nemotron.api_mode = Some(ApiMode::ChatCompletions);
        let client = OpenAIClient::new(nemotron);
        let msgs = vec![Message::system("Frozen system"), Message::user("hello")];
        let body = client.build_request_body(&msgs, &[], true, Some(test_cache_hint()), None);
        let api_msgs = body["messages"].as_array().unwrap();
        assert!(api_msgs[0]["content"].is_string());
        assert!(api_msgs[1]["content"].is_string());
    }

    #[test]
    fn openrouter_claude_and_gemini_cache_latest_tool_result_in_react_loop() {
        for model_id in ["anthropic/claude-sonnet-4", "google/gemini-2.5-pro"] {
            let mut model = ModelConfig::default();
            model.base_url = "https://openrouter.ai/api/v1".to_string();
            model.model_id = model_id.to_string();
            model.api_mode = Some(ApiMode::ChatCompletions);
            let client = OpenAIClient::new(model);

            let msgs = vec![
                Message::system("Frozen system"),
                Message::user("fix bug"),
                Message::assistant_with_tools(
                    "",
                    vec![crate::types::ToolCall {
                        id: "c1".into(),
                        call_type: "function".into(),
                        function: crate::types::FunctionCall {
                            name: "read_file".into(),
                            arguments: r#"{"path":"a.rs"}"#.into(),
                        },
                    }],
                ),
                Message::tool("c1".into(), "fn main() {}".into(), Some("read_file".into())),
                Message::system("<context_injection>\nenv\n</context_injection>"),
            ];
            let body = client.build_request_body(&msgs, &[], true, Some(test_cache_hint()), None);
            let api_msgs = body["messages"].as_array().unwrap();
            // System prompt cached.
            assert_eq!(
                api_msgs[0]["content"][0]["cache_control"],
                serde_json::json!({ "type": "ephemeral" })
            );
            // User message NOT unnecessarily mutated; latest tool result gets the breakpoint.
            assert!(api_msgs[1]["content"].is_string());
            assert_eq!(
                api_msgs[3]["content"][0]["cache_control"],
                serde_json::json!({ "type": "ephemeral" })
            );
            // Trailing dynamic context injection remains uncached.
            assert!(api_msgs[4]["content"].is_string());
        }
    }

    #[test]
    fn openai_prompt_cache_key_sent_only_for_official_openai_endpoints() {
        // Official OpenAI Responses API
        let mut oai_resp = ModelConfig::default();
        oai_resp.base_url = "https://api.openai.com/v1".to_string();
        oai_resp.model_id = "o3-mini".to_string();
        let body = OpenAIClient::new(oai_resp).build_request_body(
            &[Message::user("hi")],
            &[],
            true,
            Some(test_cache_hint()),
            None,
        );
        assert_eq!(body["prompt_cache_key"], "session-123");

        // Official OpenAI ChatCompletions
        let mut oai_chat = ModelConfig::default();
        oai_chat.base_url = "https://api.openai.com/v1".to_string();
        oai_chat.model_id = "gpt-4o".to_string();
        let body = OpenAIClient::new(oai_chat).build_request_body(
            &[Message::user("hi")],
            &[],
            true,
            Some(test_cache_hint()),
            None,
        );
        assert_eq!(body["prompt_cache_key"], "session-123");

        // Third-party gateway must NOT receive OpenAI-specific prompt_cache_key
        let mut deepseek = ModelConfig::default();
        deepseek.base_url = "https://api.deepseek.com/v1".to_string();
        deepseek.model_id = "deepseek-chat".to_string();
        let body = OpenAIClient::new(deepseek).build_request_body(
            &[Message::user("hi")],
            &[],
            true,
            Some(test_cache_hint()),
            None,
        );
        assert!(body.get("prompt_cache_key").is_none());
    }

    #[test]
    fn anthropic_1h_cache_ttl_emitted_only_when_explicitly_configured() {
        let mut model = ModelConfig::default();
        model.base_url = "https://api.anthropic.com".to_string();
        model.model_id = "claude-sonnet-4".to_string();
        model.prompt_cache_ttl = Some("1h".to_string());
        let client = OpenAIClient::new(model);

        let msgs = vec![Message::system("Frozen"), Message::user("hello")];
        let body = client.build_request_body(
            &msgs,
            &[sample_tool()],
            true,
            Some(test_cache_hint()),
            None,
        );
        let expected = serde_json::json!({ "type": "ephemeral", "ttl": "1h" });
        assert_eq!(body["tools"][0]["cache_control"], expected);
        assert_eq!(body["system"][0]["cache_control"], expected);
        assert_eq!(body["messages"][0]["content"][0]["cache_control"], expected);
    }

    #[test]
    fn chat_completions_thinking_gate_skips_strict_openai_gemini_and_openrouter() {
        for (base_url, model_id, expected) in [
            ("https://api.deepseek.com/v1", "deepseek-chat", true),
            ("https://ark.cn-beijing.volces.com/api/v3", "ep-12345", true),
            ("https://open.bigmodel.cn/api/paas/v4", "glm-5", true),
            ("https://api.openai.com/v1", "gpt-4o", false),
            (
                "https://generativelanguage.googleapis.com/v1beta/openai",
                "gemini-2.5-pro",
                false,
            ),
            ("https://openrouter.ai/api/v1", "deepseek/deepseek-r1", false),
        ] {
            let mut model = ModelConfig::default();
            model.base_url = base_url.to_string();
            model.model_id = model_id.to_string();
            model.api_mode = Some(ApiMode::ChatCompletions);
            model.thinking_enabled = true;
            let client = OpenAIClient::new(model);
            let body = client.build_request_body(&[Message::user("hi")], &[], true, None, None);
            assert_eq!(
                body.get("thinking").is_some(),
                expected,
                "unexpected thinking gate for {base_url} / {model_id}"
            );
        }
    }

    #[test]
    fn non_streaming_response_parser_supports_all_three_api_modes() {
        let chat_json = serde_json::json!({
            "choices": [{
                "message": {
                    "content": "chat reply",
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": { "name": "shell", "arguments": "{\"cmd\":\"pwd\"}" }
                    }]
                }
            }]
        });
        let (text, calls) =
            parse_chat_completion_response(ApiMode::ChatCompletions, &chat_json).unwrap();
        assert_eq!(text, "chat reply");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function.name, "shell");

        let anthropic_json = serde_json::json!({
            "content": [
                { "type": "thinking", "thinking": "hmm", "signature": "sig" },
                { "type": "text", "text": "hello " },
                { "type": "text", "text": "claude" },
                { "type": "tool_use", "id": "toolu_1", "name": "read_file", "input": { "path": "a.rs" } }
            ]
        });
        let (text, calls) =
            parse_chat_completion_response(ApiMode::AnthropicMessages, &anthropic_json).unwrap();
        assert_eq!(text, "hello claude");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "toolu_1");
        assert_eq!(calls[0].function.name, "read_file");
        assert!(calls[0].function.arguments.contains("a.rs"));

        let responses_output_text_json = serde_json::json!({
            "output_text": "direct output_text",
            "output": []
        });
        let (text, calls) =
            parse_chat_completion_response(ApiMode::Responses, &responses_output_text_json)
                .unwrap();
        assert_eq!(text, "direct output_text");
        assert!(calls.is_empty());

        let responses_items_json = serde_json::json!({
            "output": [
                {
                    "type": "message",
                    "content": [
                        { "type": "output_text", "text": "part1 " },
                        { "type": "output_text", "text": "part2" }
                    ]
                },
                {
                    "type": "function_call",
                    "call_id": "call_resp_1",
                    "name": "grep",
                    "arguments": "{\"pattern\":\"x\"}"
                }
            ]
        });
        let (text, calls) =
            parse_chat_completion_response(ApiMode::Responses, &responses_items_json).unwrap();
        assert_eq!(text, "part1 part2");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_resp_1");
        assert_eq!(calls[0].function.name, "grep");
    }

    async fn spawn_mock_server<F>(handler: F) -> (String, tokio::task::JoinHandle<()>)
    where
        F: Fn(String, String) -> (u16, String, String) + Send + Sync + 'static,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    let header_end;
                    loop {
                        let n = match sock.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            break;
                        }
                    }
                    let headers_str = String::from_utf8_lossy(&raw[..header_end]).to_string();
                    let content_len = headers_str
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            if k.trim().eq_ignore_ascii_case("content-length") {
                                v.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0);
                    while raw.len() < header_end + content_len {
                        let n = match sock.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        raw.extend_from_slice(&buf[..n]);
                    }
                    let body = String::from_utf8_lossy(
                        &raw[header_end..raw.len().min(header_end + content_len)],
                    )
                    .to_string();
                    let (status, extra_headers, resp_body) = handler(headers_str, body);
                    let resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra_headers}Connection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}/v1"), handle)
    }

    #[tokio::test]
    async fn fallback_rebuilds_body_endpoint_and_parses_fallback_api_mode() {
        let primary_hits = Arc::new(AtomicUsize::new(0));
        let p_hits = primary_hits.clone();
        let (primary_url, p_handle) = spawn_mock_server(move |req_head, _body| {
            p_hits.fetch_add(1, Ordering::SeqCst);
            assert!(req_head.starts_with("POST /v1/messages "));
            (
                429,
                "Retry-After: 0\r\n".to_string(),
                r#"{"error":"rate limited"}"#.to_string(),
            )
        })
        .await;

        let fallback_seen_model = Arc::new(parking_lot::Mutex::new(String::new()));
        let fb_model = fallback_seen_model.clone();
        let (fallback_url, fb_handle) = spawn_mock_server(move |req_head, body| {
            assert!(req_head.starts_with("POST /v1/chat/completions "));
            let v: Value = serde_json::from_str(&body).unwrap();
            *fb_model.lock() = v["model"].as_str().unwrap_or("").to_string();
            assert!(v.get("messages").is_some());
            assert!(v.get("system").is_none(), "must not send Anthropic body to ChatCompletions");
            (
                200,
                String::new(),
                r#"{"choices":[{"message":{"content":"from fallback"}}]}"#.to_string(),
            )
        })
        .await;

        let mut fb_cfg = ModelConfig::default();
        fb_cfg.base_url = fallback_url;
        fb_cfg.api_key = "fb-key".to_string();
        fb_cfg.model_id = "gpt-4o-mini".to_string();
        fb_cfg.api_mode = Some(ApiMode::ChatCompletions);

        let mut primary_cfg = ModelConfig::default();
        primary_cfg.base_url = primary_url;
        primary_cfg.api_key = "ant-key".to_string();
        primary_cfg.model_id = "claude-sonnet-4".to_string();
        primary_cfg.api_mode = Some(ApiMode::AnthropicMessages);

        let client =
            OpenAIClient::with_fallback(primary_cfg, Some(OpenAIClient::new(fb_cfg)));
        let (text, calls) = client
            .chat_completion(&[Message::system("sys"), Message::user("hi")], &[])
            .await
            .unwrap();

        assert_eq!(text, "from fallback");
        assert!(calls.is_empty());
        assert_eq!(primary_hits.load(Ordering::SeqCst), 3);
        assert_eq!(fallback_seen_model.lock().as_str(), "gpt-4o-mini");

        p_handle.abort();
        fb_handle.abort();
    }

    #[tokio::test]
    async fn non_retryable_client_errors_return_immediately_without_retries() {
        for status in [400u16, 401, 403, 404, 422] {
            let hits = Arc::new(AtomicUsize::new(0));
            let h = hits.clone();
            let (url, handle) = spawn_mock_server(move |_req, _body| {
                h.fetch_add(1, Ordering::SeqCst);
                (status, String::new(), r#"{"error":"bad request"}"#.to_string())
            })
            .await;

            let mut cfg = ModelConfig::default();
            cfg.base_url = url;
            cfg.api_key = "k".to_string();
            cfg.model_id = "gpt-4o-mini".to_string();
            cfg.api_mode = Some(ApiMode::ChatCompletions);
            let client = OpenAIClient::new(cfg);

            let res = client.chat_completion(&[Message::user("hi")], &[]).await;
            assert!(res.is_err(), "status {status} should error");
            assert_eq!(
                hits.load(Ordering::SeqCst),
                1,
                "status {status} must not be retried"
            );
            assert_eq!(client.circuit_breaker.failure_count(), 1);
            handle.abort();
        }
    }

    #[tokio::test]
    async fn circuit_breaker_records_one_failure_per_exhausted_request() {
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let (url, handle) = spawn_mock_server(move |_req, _body| {
            h.fetch_add(1, Ordering::SeqCst);
            (
                429,
                "Retry-After: 0\r\n".to_string(),
                r#"{"error":"busy"}"#.to_string(),
            )
        })
        .await;

        let mut cfg = ModelConfig::default();
        cfg.base_url = url;
        cfg.api_key = "k".to_string();
        cfg.model_id = "gpt-4o-mini".to_string();
        cfg.api_mode = Some(ApiMode::ChatCompletions);
        let client = OpenAIClient::new(cfg);

        // One failed request does 3 internal attempts, yet records only 1 CB failure.
        assert!(client.chat_completion(&[Message::user("hi")], &[]).await.is_err());
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        assert_eq!(client.circuit_breaker.failure_count(), 1);
        assert_eq!(client.circuit_breaker.state(), CircuitState::Closed);

        // Four more failed requests reach threshold=5 and open the circuit.
        for _ in 0..4 {
            assert!(client.chat_completion(&[Message::user("hi")], &[]).await.is_err());
        }
        assert_eq!(hits.load(Ordering::SeqCst), 15);
        assert_eq!(client.circuit_breaker.failure_count(), 5);
        assert_eq!(client.circuit_breaker.state(), CircuitState::Open);

        // Next call fails locally via open circuit without hitting the server.
        let err = client
            .chat_completion(&[Message::user("hi")], &[])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("temporarily unavailable"));
        assert_eq!(hits.load(Ordering::SeqCst), 15);

        handle.abort();
    }

    #[tokio::test]
    async fn chat_completion_end_to_end_works_across_all_three_api_modes() {
        for (mode, expected_path, resp_body, expected_text) in [
            (
                ApiMode::ChatCompletions,
                "POST /v1/chat/completions ",
                r#"{"choices":[{"message":{"content":"hello chat"}}]}"#,
                "hello chat",
            ),
            (
                ApiMode::AnthropicMessages,
                "POST /v1/messages ",
                r#"{"content":[{"type":"text","text":"hello "},{"type":"text","text":"anthropic"}]}"#,
                "hello anthropic",
            ),
            (
                ApiMode::Responses,
                "POST /v1/responses ",
                r#"{"output":[{"type":"message","content":[{"type":"output_text","text":"hello responses"}]}]}"#,
                "hello responses",
            ),
        ] {
            let expected_path = expected_path.to_string();
            let resp_body = resp_body.to_string();
            let (url, handle) = spawn_mock_server(move |req_head, _body| {
                assert!(
                    req_head.starts_with(&expected_path),
                    "expected {expected_path}, got {req_head}"
                );
                (200, String::new(), resp_body.clone())
            })
            .await;

            let mut cfg = ModelConfig::default();
            cfg.base_url = url;
            cfg.api_key = "test-key".to_string();
            cfg.model_id = "test-model".to_string();
            cfg.api_mode = Some(mode);
            let client = OpenAIClient::new(cfg);

            let (text, calls) = client
                .chat_completion(&[Message::user("hi")], &[])
                .await
                .unwrap();
            assert_eq!(text, expected_text);
            assert!(calls.is_empty());
            handle.abort();
        }
    }

    #[test]
    fn shared_circuit_breaker_and_http_pool_reuse_across_clients() {
        let mut cfg_a = ModelConfig::default();
        cfg_a.base_url = "https://shared-test-endpoint.invalid/v1/".to_string();
        cfg_a.model_id = "shared-model-a".to_string();
        cfg_a.request_timeout_secs = 45;

        let mut cfg_b = cfg_a.clone();
        cfg_b.base_url = "https://shared-test-endpoint.invalid/v1".to_string();

        let client_a = OpenAIClient::new(cfg_a);
        let client_b = OpenAIClient::new(cfg_b);

        assert!(
            Arc::ptr_eq(&client_a.circuit_breaker, &client_b.circuit_breaker),
            "clients targeting the same (base_url, model_id) must share circuit breaker state"
        );

        let mut cfg_other = ModelConfig::default();
        cfg_other.base_url = "https://other-endpoint.invalid/v1".to_string();
        cfg_other.model_id = "shared-model-b".to_string();
        let mut client_c = OpenAIClient::new(cfg_other);
        assert!(
            !Arc::ptr_eq(&client_a.circuit_breaker, &client_c.circuit_breaker),
            "different endpoints must have distinct circuit breakers"
        );

        // Switching model to cfg_a's endpoint adopts its shared circuit breaker.
        let mut target = ModelConfig::default();
        target.base_url = "https://shared-test-endpoint.invalid/v1".to_string();
        target.model_id = "shared-model-a".to_string();
        client_c.switch_model(target);
        assert!(Arc::ptr_eq(
            &client_a.circuit_breaker,
            &client_c.circuit_breaker
        ));
    }
}
