use crate::client::resilience::{ModelCallError, is_context_overflow_message};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RecoveryStrategy {
    RetryWithBackoff {
        max_retries: u32,
        base_delay_ms: u64,
    },
    TokenEscalation {
        increase_factor: f64,
        max_tokens_limit: u32,
    },
    FallbackModel {
        model_name: String,
    },
    ContextCompact {
        target_ratio: f64,
    },
    PathSwitch {
        suggestion: String,
    },
}

pub struct RecoveryContext {
    pub attempt: u32,
    pub last_error: Option<String>,
    pub token_count: usize,
    pub max_tokens: usize,
    pub model_name: String,
}

impl RecoveryContext {
    pub fn new(model_name: &str, max_tokens: usize) -> Self {
        Self {
            attempt: 0,
            last_error: None,
            token_count: 0,
            max_tokens,
            model_name: model_name.to_string(),
        }
    }

    pub fn record_error(&mut self, error: &str) {
        self.attempt += 1;
        self.last_error = Some(error.to_string());
    }

    pub fn record_success(&mut self) {
        self.attempt = 0;
        self.last_error = None;
    }
}

pub struct RecoveryEngine {
    _strategies: Vec<RecoveryStrategy>,
    fallback_model: Option<String>,
    max_retries: u32,
    token_escalation_factor: f64,
    compact_threshold: f64,
}

impl Default for RecoveryEngine {
    fn default() -> Self {
        Self {
            _strategies: vec![RecoveryStrategy::RetryWithBackoff {
                max_retries: 3,
                base_delay_ms: 500,
            }],
            fallback_model: None,
            max_retries: 3,
            token_escalation_factor: 1.5,
            compact_threshold: 0.55,
        }
    }
}

impl RecoveryEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_fallback_model(mut self, model: &str) -> Self {
        self.fallback_model = Some(model.to_string());
        self
    }

    pub fn with_max_retries(mut self, max: u32) -> Self {
        self.max_retries = max;
        self
    }

    pub fn max_retries(&self) -> u32 {
        self.max_retries
    }

    pub fn determine_strategy(&self, ctx: &RecoveryContext) -> RecoveryAction {
        if let Some(ref error) = ctx.last_error {
            let err_lower = error.to_ascii_lowercase();
            if is_context_overflow_message(&err_lower) {
                let escalated_target = (self.compact_threshold
                    - 0.1 * (ctx.attempt.saturating_sub(1) as f64))
                    .clamp(0.25, self.compact_threshold);
                return RecoveryAction::CompactContext {
                    target_ratio: escalated_target,
                };
            }

            // Non-retryable 4xx configuration / auth / validation errors must fail
            // immediately instead of burning through generic retries.
            let is_non_retryable_client = [
                "http 400",
                "http 401",
                "http 403",
                "http 404",
                "http 422",
                "invalid api key",
                "unauthorized",
                "non-retryable client error",
            ]
            .iter()
            .any(|kw| err_lower.contains(kw));
            if is_non_retryable_client {
                return RecoveryAction::Fail;
            }

            // Locally open circuit breaker: switch to fallback if configured,
            // otherwise fail fast instead of spinning against an open breaker.
            let is_circuit_open = err_lower.contains("temporarily unavailable after repeated failures")
                || err_lower.contains("health probe is already in flight");
            if is_circuit_open {
                if let Some(ref fallback) = self.fallback_model {
                    return RecoveryAction::SwitchModel {
                        model: fallback.clone(),
                    };
                }
                return RecoveryAction::Fail;
            }

            if err_lower.contains("rate limit") || err_lower.contains("429") {
                if ctx.attempt >= self.max_retries {
                    if let Some(ref fallback) = self.fallback_model {
                        return RecoveryAction::SwitchModel {
                            model: fallback.clone(),
                        };
                    }
                    return RecoveryAction::Fail;
                }
                return RecoveryAction::Retry {
                    delay_ms: 500 * 2u64.pow(ctx.attempt.min(6)),
                    reason: RetryReason::RateLimit,
                };
            }

            // Network-level errors — stream drops, timeouts, connection resets.
            let is_network_error = [
                "timeout",
                "timed out",
                "connection",
                "reset",
                "broken pipe",
                "connection refused",
                "eof",
                "unexpected eof",
                "dns",
            ]
            .iter()
            .any(|kw| err_lower.contains(kw));

            let is_server_error = [
                "http 500",
                "http 502",
                "http 503",
                "http 504",
                "500 internal",
                "502 bad gateway",
                "503 service",
                "504 gateway",
                "server error",
                "empty response",
                "no useful events",
                "sse stream",
                "stream error",
                "stream interrupted",
            ]
            .iter()
            .any(|kw| err_lower.contains(kw));

            if is_network_error || is_server_error {
                if ctx.attempt >= self.max_retries {
                    if let Some(ref fallback) = self.fallback_model {
                        return RecoveryAction::SwitchModel {
                            model: fallback.clone(),
                        };
                    }
                    return RecoveryAction::Fail;
                }
                let reason = if is_network_error {
                    RetryReason::NetworkError
                } else {
                    RetryReason::ServerError
                };
                return RecoveryAction::Retry {
                    delay_ms: 1000 * 2u64.pow(ctx.attempt.min(6)),
                    reason,
                };
            }

            // Output token truncation — avoid broad `"length"` which false-positives
            // on HTTP `"content-length"` errors.
            let is_output_truncated = [
                "truncat",
                "due to length",
                "output length",
                "finish_reason: length",
                "max_tokens",
            ]
            .iter()
            .any(|kw| err_lower.contains(kw));
            if is_output_truncated {
                let model_cap =
                    crate::model_capabilities::lookup_capabilities(&ctx.model_name)
                        .max_output_tokens;
                let cap = model_cap.unwrap_or(32_768);
                let new_max =
                    ((ctx.max_tokens as f64 * self.token_escalation_factor) as u32)
                        .min(cap)
                        .max(1);
                return RecoveryAction::EscalateTokens {
                    new_max_tokens: new_max,
                };
            }

            if ctx.attempt < self.max_retries {
                return RecoveryAction::Retry {
                    delay_ms: 500 * 2u64.pow(ctx.attempt.min(6)),
                    reason: RetryReason::Generic,
                };
            }

            if let Some(ref fallback) = self.fallback_model {
                return RecoveryAction::SwitchModel {
                    model: fallback.clone(),
                };
            }
        }

        RecoveryAction::Fail
    }

    /// Strategy selector used by `Run::try_recover` *after* `run_model_phase`
    /// has already executed the unified transient retry budget.
    ///
    /// Performs semantic recoveries (`CompactContext`, `EscalateTokens`,
    /// `SwitchModel`), and never spawns a redundant outer retry loop on top of
    /// already-exhausted transient network/429/5xx/stream errors.
    pub fn determine_strategy_after_stream_phase(
        &self,
        ctx: &RecoveryContext,
        model_err: Option<&ModelCallError>,
    ) -> RecoveryAction {
        if let Some(err) = model_err {
            return match err {
                ModelCallError::NonRetryableClient {
                    is_context_overflow: true,
                    ..
                } => {
                    let escalated_target = (self.compact_threshold
                        - 0.1 * (ctx.attempt.saturating_sub(1) as f64))
                        .clamp(0.25, self.compact_threshold);
                    RecoveryAction::CompactContext {
                        target_ratio: escalated_target,
                    }
                }
                ModelCallError::NonRetryableClient {
                    is_context_overflow: false,
                    ..
                } => RecoveryAction::Fail,
                ModelCallError::CircuitOpen { .. }
                | ModelCallError::RateLimited { .. }
                | ModelCallError::ServerError { .. }
                | ModelCallError::Network { .. }
                | ModelCallError::StreamInterrupted { .. }
                | ModelCallError::EmptyResponse => {
                    if let Some(ref fallback) = self.fallback_model {
                        RecoveryAction::SwitchModel {
                            model: fallback.clone(),
                        }
                    } else {
                        RecoveryAction::Fail
                    }
                }
            };
        }

        match self.determine_strategy(ctx) {
            // Transient retry budget was already spent inside `run_model_phase`.
            RecoveryAction::Retry { .. } => {
                if let Some(ref fallback) = self.fallback_model {
                    RecoveryAction::SwitchModel {
                        model: fallback.clone(),
                    }
                } else {
                    RecoveryAction::Fail
                }
            }
            other => other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryReason {
    RateLimit,
    NetworkError,
    ServerError,
    Generic,
}

impl RetryReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::RateLimit => "rate limit",
            Self::NetworkError => "network error",
            Self::ServerError => "server error",
            Self::Generic => "generic",
        }
    }
}

#[derive(Debug, Clone)]
pub enum RecoveryAction {
    Retry { delay_ms: u64, reason: RetryReason },
    EscalateTokens { new_max_tokens: u32 },
    SwitchModel { model: String },
    CompactContext { target_ratio: f64 },
    Fail,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_retry_on_rate_limit() {
        let engine = RecoveryEngine::new();
        let mut ctx = RecoveryContext::new("test", 4096);
        ctx.record_error("rate limit exceeded");

        match engine.determine_strategy(&ctx) {
            RecoveryAction::Retry { delay_ms, .. } => assert!(delay_ms > 0),
            _ => panic!("expected Retry"),
        }
    }

    #[test]
    fn test_escalate_tokens_on_truncation() {
        let engine = RecoveryEngine::new();
        let mut ctx = RecoveryContext::new("test", 4096);
        ctx.record_error("response was truncated due to length");

        match engine.determine_strategy(&ctx) {
            RecoveryAction::EscalateTokens { new_max_tokens } => assert!(new_max_tokens > 4096),
            _ => panic!("expected EscalateTokens"),
        }
    }

    #[test]
    fn test_compact_on_context_too_long() {
        let engine = RecoveryEngine::new();
        let mut ctx = RecoveryContext::new("test", 4096);
        ctx.record_error("context length exceeded");

        match engine.determine_strategy(&ctx) {
            RecoveryAction::CompactContext { .. } => {}
            _ => panic!("expected CompactContext"),
        }
    }

    #[test]
    fn test_fallback_model_after_max_retries() {
        let engine = RecoveryEngine::new()
            .with_fallback_model("gpt-3.5")
            .with_max_retries(2);
        let mut ctx = RecoveryContext::new("test", 4096);
        ctx.record_error("rate limit");
        ctx.record_error("rate limit");
        ctx.record_error("rate limit");

        match engine.determine_strategy(&ctx) {
            RecoveryAction::SwitchModel { model } => assert_eq!(model, "gpt-3.5"),
            _ => panic!("expected SwitchModel"),
        }
    }

    #[test]
    fn test_fail_with_no_strategy() {
        let engine = RecoveryEngine::new();
        let ctx = RecoveryContext::new("test", 4096);

        match engine.determine_strategy(&ctx) {
            RecoveryAction::Fail => {}
            _ => panic!("expected Fail"),
        }
    }

    #[test]
    fn test_context_too_long_keyword_variants_compact() {
        // Both "too long", "context length", and provider-specific overflow phrases
        // (case-insensitive) should map to CompactContext, escalating target_ratio
        // on repeated attempts.
        let engine = RecoveryEngine::new();
        for kw in [
            "context too long",
            "Prompt is too long: 210000 tokens > 200000 maximum",
            "maximum context length",
            "CONTEXT_LENGTH_EXCEEDED",
            "exceeds context window",
            "exceeds the maximum number of tokens",
            "Maximum token limit reached",
        ] {
            let mut ctx = RecoveryContext::new("model", 4096);
            ctx.record_error(kw);
            match engine.determine_strategy(&ctx) {
                RecoveryAction::CompactContext { target_ratio } => {
                    assert!((target_ratio - 0.55).abs() < 1e-6, "kw={kw} ratio={target_ratio}");
                }
                other => panic!("for '{kw}' expected CompactContext, got {other:?}"),
            }
            ctx.record_error(kw);
            match engine.determine_strategy(&ctx) {
                RecoveryAction::CompactContext { target_ratio } => {
                    assert!(target_ratio < 0.55, "2nd attempt should compact more aggressively");
                }
                other => panic!("for 2nd '{kw}' expected CompactContext, got {other:?}"),
            }
        }
    }

    #[test]
    fn test_switch_model_on_consecutive_rate_limits() {
        let engine = RecoveryEngine::new().with_fallback_model("fallback-model");
        let mut ctx = RecoveryContext::new("model", 4096);
        for _ in 0..3 {
            ctx.record_error("rate limit exceeded");
        }

        match engine.determine_strategy(&ctx) {
            RecoveryAction::SwitchModel { model } => assert_eq!(model, "fallback-model"),
            _ => panic!("expected SwitchModel"),
        }
    }

    #[test]
    fn test_switch_to_fallback_on_network_error_after_retries() {
        // Mirrors the contract the Run's SwitchModel recovery path relies on
        // (recovery.rs): after max_retries, a network error routes to the fallback.
        let engine = RecoveryEngine::new().with_fallback_model("fallback-model");
        let mut ctx = RecoveryContext::new("model", 4096);
        for _ in 0..3 {
            ctx.record_error("connection reset");
        }
        match engine.determine_strategy(&ctx) {
            RecoveryAction::SwitchModel { model } => assert_eq!(model, "fallback-model"),
            other => panic!("expected SwitchModel after retries, got {other:?}"),
        }
    }

    #[test]
    fn test_retry_backoff_grows_exponentially() {
        let engine = RecoveryEngine::new();
        let mut delays = Vec::new();
        for i in 0..3 {
            let mut ctx = RecoveryContext::new("model", 4096);
            ctx.attempt = i;
            ctx.last_error = Some("transient".into());
            match engine.determine_strategy(&ctx) {
                RecoveryAction::Retry { delay_ms, .. } => delays.push(delay_ms),
                other => panic!("attempt {i}: expected Retry, got {other:?}"),
            }
        }
        assert_eq!(delays[0], 500);
        assert_eq!(delays[1], 1000);
        assert_eq!(delays[2], 2000);
    }

    #[test]
    fn test_escalate_tokens_scales_by_factor() {
        // token_escalation_factor default = 1.5
        let engine = RecoveryEngine::new();
        let mut ctx = RecoveryContext::new("model", 4096);
        ctx.record_error("input truncat");
        match engine.determine_strategy(&ctx) {
            RecoveryAction::EscalateTokens { new_max_tokens } => {
                // (4096 * 1.5) = 6144
                assert_eq!(new_max_tokens, 6144);
            }
            other => panic!("expected EscalateTokens, got {other:?}"),
        }
    }

    #[test]
    fn test_escalate_tokens_clamps_to_sane_output_limit() {
        let engine = RecoveryEngine::new();

        // Unknown model falls back to 32_768 cap even if ctx.max_tokens was huge.
        let mut unknown = RecoveryContext::new("unknown-model", 200_000);
        unknown.record_error("output truncated due to length");
        match engine.determine_strategy(&unknown) {
            RecoveryAction::EscalateTokens { new_max_tokens } => {
                assert_eq!(new_max_tokens, 32_768);
            }
            other => panic!("expected EscalateTokens, got {other:?}"),
        }

        // Known model with tighter output cap (deepseek-chat = 8_192) clamps to model cap.
        let mut ds = RecoveryContext::new("deepseek-chat", 8_192);
        ds.record_error("truncated due to length");
        match engine.determine_strategy(&ds) {
            RecoveryAction::EscalateTokens { new_max_tokens } => {
                assert_eq!(new_max_tokens, 8_192);
            }
            other => panic!("expected EscalateTokens, got {other:?}"),
        }

        // Known model with 16_384 cap (gpt-4o) clamps to 16_384.
        let mut gpt = RecoveryContext::new("gpt-4o", 12_000);
        gpt.record_error("truncated due to length");
        match engine.determine_strategy(&gpt) {
            RecoveryAction::EscalateTokens { new_max_tokens } => {
                assert_eq!(new_max_tokens, 16_384);
            }
            other => panic!("expected EscalateTokens, got {other:?}"),
        }
    }

    #[test]
    fn non_retryable_4xx_and_false_positive_substrings_fail_immediately() {
        let engine = RecoveryEngine::new();
        for err in [
            "The AI model service rejected the request (HTTP 401). Details: invalid api key",
            "The AI model service rejected the request (HTTP 404). Details: model not found",
            "The AI model service rejected the request (HTTP 400). Details: invalid content-length header",
            "The AI model service rejected the request (HTTP 400). Details: invalid parameter: stream must be boolean",
            "The AI model service rejected the request (HTTP 422). Details: bad schema",
        ] {
            let mut ctx = RecoveryContext::new("gpt-4o", 4096);
            ctx.record_error(err);
            assert!(
                matches!(engine.determine_strategy(&ctx), RecoveryAction::Fail),
                "non-retryable error '{err}' must Fail immediately"
            );
        }
    }

    #[test]
    fn rate_limit_and_network_stop_after_max_retries_without_fallback() {
        let engine = RecoveryEngine::new().with_max_retries(2);
        let mut ctx = RecoveryContext::new("gpt-4o", 4096);
        ctx.record_error("HTTP 429 rate limit");
        assert!(matches!(
            engine.determine_strategy(&ctx),
            RecoveryAction::Retry { .. }
        ));
        ctx.record_error("HTTP 429 rate limit");
        assert!(matches!(
            engine.determine_strategy(&ctx),
            RecoveryAction::Fail
        ));

        let mut net_ctx = RecoveryContext::new("gpt-4o", 4096);
        net_ctx.record_error("connection reset");
        net_ctx.record_error("connection reset");
        assert!(matches!(
            engine.determine_strategy(&net_ctx),
            RecoveryAction::Fail
        ));
    }

    #[test]
    fn after_stream_phase_avoids_duplicate_transient_retries_but_keeps_semantic_recovery() {
        let engine = RecoveryEngine::new();
        let mut ctx = RecoveryContext::new("gpt-4o", 4096);
        ctx.record_error("overflow");

        // Context overflow still triggers immediate compaction!
        let overflow = ModelCallError::NonRetryableClient {
            status: 400,
            detail: "maximum context length exceeded".into(),
            is_context_overflow: true,
        };
        assert!(matches!(
            engine.determine_strategy_after_stream_phase(&ctx, Some(&overflow)),
            RecoveryAction::CompactContext { .. }
        ));

        // 401 fails fast.
        let auth = ModelCallError::NonRetryableClient {
            status: 401,
            detail: "bad key".into(),
            is_context_overflow: false,
        };
        assert!(matches!(
            engine.determine_strategy_after_stream_phase(&ctx, Some(&auth)),
            RecoveryAction::Fail
        ));

        // Transient 502 already exhausted inside run_model_phase must NOT loop again without fallback.
        let server = ModelCallError::ServerError { status: 502 };
        assert!(matches!(
            engine.determine_strategy_after_stream_phase(&ctx, Some(&server)),
            RecoveryAction::Fail
        ));

        // With fallback configured, exhausted 502 / open circuit switches directly to fallback.
        let engine_fb = RecoveryEngine::new().with_fallback_model("backup-model");
        assert!(matches!(
            engine_fb.determine_strategy_after_stream_phase(&ctx, Some(&server)),
            RecoveryAction::SwitchModel { ref model } if model == "backup-model"
        ));
        let open = ModelCallError::CircuitOpen {
            retry_after_secs: Some(30),
            message: "open".into(),
        };
        assert!(matches!(
            engine_fb.determine_strategy_after_stream_phase(&ctx, Some(&open)),
            RecoveryAction::SwitchModel { ref model } if model == "backup-model"
        ));
    }
}
