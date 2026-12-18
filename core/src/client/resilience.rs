use parking_lot::Mutex;
use rand::Rng;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Upper bound on honoring an upstream `Retry-After` header so a misbehaving
/// or quota-exhausted provider cannot stall an interactive turn for an hour.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);

/// Structured classification of model API / streaming errors so every layer
/// (HTTP client, stream loop, recovery engine, UI notices) reacts accurately
/// without brittle substring matching or nested retry amplification.
#[derive(Debug, Clone, thiserror::Error)]
pub enum ModelCallError {
    /// HTTP 400/401/403/404/422 etc. — retrying the identical payload will never
    /// succeed and must never trip the provider's circuit breaker.
    #[error(
        "The AI model service rejected the request (HTTP {status}). This is usually a configuration problem — e.g. an invalid API key, model name, or request parameter. Details: {detail}"
    )]
    NonRetryableClient {
        status: u16,
        detail: String,
        is_context_overflow: bool,
    },

    /// Circuit breaker is already open for this endpoint/model. Callers must
    /// not spin-retry against a locally open breaker.
    #[error("{message}")]
    CircuitOpen {
        retry_after_secs: Option<u64>,
        message: String,
    },

    /// HTTP 429 rate limit — retryable, carrying a capped `Retry-After` hint if provided.
    #[error(
        "The AI model service is rate-limiting requests right now (HTTP 429). Please wait a moment and try again."
    )]
    RateLimited { retry_after_ms: Option<u64> },

    /// HTTP 5xx server error — transient and retryable.
    #[error(
        "The AI model service is temporarily unavailable (HTTP {status}). This is usually a brief overload on the provider's side — please try again shortly."
    )]
    ServerError { status: u16 },

    /// Transport-level failure (DNS, TCP connect, TLS, TTFB header timeout).
    #[error(
        "I couldn't reach the AI model service ({detail}). Please check your internet connection and the provider's status, then try again."
    )]
    Network { detail: String, is_timeout: bool },

    /// SSE stream dropped mid-response or exceeded the chunk idle timeout.
    #[error("Stream interrupted ({detail})")]
    StreamInterrupted { detail: String },

    /// Provider closed SSE cleanly (200 OK) with zero content and zero tool calls.
    #[error("Empty response from model — SSE stream had no useful events")]
    EmptyResponse,
}

impl ModelCallError {
    /// True iff retrying the same request (or continuing the stream) can succeed.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::RateLimited { .. }
                | Self::ServerError { .. }
                | Self::Network { .. }
                | Self::StreamInterrupted { .. }
                | Self::EmptyResponse
        )
    }

    /// True iff this failure indicates provider-side unhealthiness that should
    /// count toward tripping the shared circuit breaker.
    pub fn should_trip_circuit_breaker(&self) -> bool {
        self.is_retryable()
    }

    /// True iff the provider rejected the prompt for exceeding context limits.
    pub fn is_context_overflow(&self) -> bool {
        matches!(
            self,
            Self::NonRetryableClient {
                is_context_overflow: true,
                ..
            }
        )
    }

    /// Optional server-requested retry delay in milliseconds (already capped).
    pub fn retry_after_ms(&self) -> Option<u64> {
        match self {
            Self::RateLimited { retry_after_ms } => *retry_after_ms,
            _ => None,
        }
    }

    /// Concise machine-readable reason tag embedded in retry notices so the UI
    /// can show why a retry is happening instead of a generic "unreachable" line.
    pub fn retry_reason_tag(&self) -> String {
        match self {
            Self::RateLimited { .. } => "rate limit".to_string(),
            Self::ServerError { status } => format!("server error {status}"),
            Self::Network {
                is_timeout: true, ..
            } => "timeout".to_string(),
            Self::Network {
                is_timeout: false, ..
            } => "network error".to_string(),
            Self::StreamInterrupted { .. } => "stream interrupted".to_string(),
            Self::EmptyResponse => "empty response".to_string(),
            Self::CircuitOpen { .. } => "circuit open".to_string(),
            Self::NonRetryableClient { status, .. } => format!("client error {status}"),
        }
    }
}

/// Shared detector for provider context-window overflow messages so both HTTP
/// 4xx classification and `RecoveryEngine` agree on the exact same phrases.
pub fn is_context_overflow_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    [
        "too long",
        "context length",
        "context_length_exceeded",
        "context window",
        "maximum token",
        "token limit",
        "input is too large",
        "request too large",
        "exceeds the maximum",
        "prompt is too long",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

/// Parse an HTTP `Retry-After` header (integer seconds or RFC 2822 HTTP-date)
/// and strictly cap it at `max_delay`.
pub fn parse_retry_after(header_value: &str, max_delay: Duration) -> Option<Duration> {
    let trimmed = header_value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(Duration::from_secs(secs).min(max_delay));
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(trimmed) {
        let now = chrono::Utc::now();
        let diff = dt.with_timezone(&chrono::Utc).signed_duration_since(now);
        let millis = diff.num_milliseconds().max(0) as u64;
        return Some(Duration::from_millis(millis).min(max_delay));
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CircuitState {
    Closed,   // Normal operation
    Open,     // Failing, blocking requests
    HalfOpen, // Testing if the service is back
}

pub struct CircuitBreakerConfig {
    pub failure_threshold: u32,
    pub reset_timeout: Duration,
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            failure_threshold: 5,
            reset_timeout: Duration::from_secs(60),
        }
    }
}

pub struct CircuitBreaker {
    config: CircuitBreakerConfig,
    state: Mutex<CircuitBreakerStateData>,
}

struct CircuitBreakerStateData {
    state: CircuitState,
    failure_count: u32,
    last_failure_time: Option<Instant>,
}

impl CircuitBreaker {
    pub fn new(config: CircuitBreakerConfig) -> Arc<Self> {
        Arc::new(Self {
            config,
            state: Mutex::new(CircuitBreakerStateData {
                state: CircuitState::Closed,
                failure_count: 0,
                last_failure_time: None,
            }),
        })
    }

    pub fn acquire_permit(&self) -> Result<(), (Option<u64>, String)> {
        let mut state = self.state.lock();

        match state.state {
            CircuitState::Closed => Ok(()),
            CircuitState::Open => {
                if let Some(last_fail) = state.last_failure_time {
                    if last_fail.elapsed() >= self.config.reset_timeout {
                        state.state = CircuitState::HalfOpen;
                        state.last_failure_time = Some(Instant::now());
                        return Ok(());
                    }
                    let remaining = self
                        .config
                        .reset_timeout
                        .saturating_sub(last_fail.elapsed());
                    let secs = remaining.as_secs().max(1);
                    return Err((
                        Some(secs),
                        format!(
                            "The AI provider is temporarily unavailable after repeated failures. Try again in about {secs}s."
                        ),
                    ));
                }
                Err((
                    None,
                    "The AI provider is temporarily unavailable after repeated failures. Try again in a minute."
                        .to_string(),
                ))
            }
            CircuitState::HalfOpen => {
                // Only allow one probe request per reset window.
                if let Some(last_probe) = state.last_failure_time
                    && last_probe.elapsed() >= self.config.reset_timeout
                {
                    state.last_failure_time = Some(Instant::now());
                    return Ok(());
                }
                Err((
                    None,
                    "The AI provider is recovering and a health probe is already in flight. Try again shortly."
                        .to_string(),
                ))
            }
        }
    }

    pub fn state(&self) -> CircuitState {
        self.state.lock().state
    }

    pub fn failure_count(&self) -> u32 {
        self.state.lock().failure_count
    }

    pub fn record_success(&self) {
        let mut state = self.state.lock();
        state.failure_count = 0;
        state.state = CircuitState::Closed;
    }

    pub fn record_failure(&self) {
        let mut state = self.state.lock();
        state.failure_count += 1;
        state.last_failure_time = Some(Instant::now());

        if state.failure_count >= self.config.failure_threshold {
            state.state = CircuitState::Open;
        }
    }
}

/// Equal-jitter exponential backoff: `delay ∈ [0.5 * cap, 1.0 * cap]`.
/// Prevents thundering herds across concurrent subagents/channels while still
/// guaranteeing a bounded, predictable wait window.
pub fn calculate_backoff(attempt: u32, base_delay: Duration, max_delay: Duration) -> Duration {
    let factor = 2_u32.pow(attempt.min(6));
    let cap = base_delay.saturating_mul(factor).min(max_delay);
    let cap_ms = cap.as_millis() as u64;
    if cap_ms <= 1 {
        return cap;
    }
    let half = cap_ms / 2;
    let jitter = rand::thread_rng().gen_range(0..=(cap_ms - half));
    Duration::from_millis(half + jitter)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_after_threshold_and_recovers_via_single_half_open_probe() {
        let cb = CircuitBreaker::new(CircuitBreakerConfig {
            failure_threshold: 3,
            reset_timeout: Duration::from_millis(20),
        });

        assert_eq!(cb.state(), CircuitState::Closed);
        assert!(cb.acquire_permit().is_ok());

        cb.record_failure();
        cb.record_failure();
        assert_eq!(cb.failure_count(), 2);
        assert_eq!(cb.state(), CircuitState::Closed);

        cb.record_failure();
        assert_eq!(cb.failure_count(), 3);
        assert_eq!(cb.state(), CircuitState::Open);
        assert!(cb.acquire_permit().is_err());

        std::thread::sleep(Duration::from_millis(25));

        // Exactly one probe enters HalfOpen; concurrent callers wait.
        assert!(cb.acquire_permit().is_ok());
        assert_eq!(cb.state(), CircuitState::HalfOpen);
        assert!(cb.acquire_permit().is_err());

        // Probe failure re-opens immediately.
        cb.record_failure();
        assert_eq!(cb.state(), CircuitState::Open);

        std::thread::sleep(Duration::from_millis(25));
        assert!(cb.acquire_permit().is_ok());
        cb.record_success();
        assert_eq!(cb.state(), CircuitState::Closed);
        assert_eq!(cb.failure_count(), 0);
    }

    #[test]
    fn parse_retry_after_caps_huge_values_and_supports_http_dates() {
        let max = Duration::from_secs(30);
        assert_eq!(parse_retry_after("0", max), Some(Duration::from_secs(0)));
        assert_eq!(parse_retry_after("5", max), Some(Duration::from_secs(5)));
        // Upstream returning 3600s must be strictly capped so turns never freeze.
        assert_eq!(parse_retry_after("3600", max), Some(max));

        let future = (chrono::Utc::now() + chrono::Duration::seconds(10)).to_rfc2822();
        let parsed = parse_retry_after(&future, max).expect("valid HTTP date");
        assert!(parsed <= Duration::from_secs(11));

        let far_future = (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc2822();
        assert_eq!(parse_retry_after(&far_future, max), Some(max));
        assert_eq!(parse_retry_after("not-a-date", max), None);
    }

    #[test]
    fn model_call_error_classification_separates_client_and_transient_errors() {
        let auth_err = ModelCallError::NonRetryableClient {
            status: 401,
            detail: "invalid api key".into(),
            is_context_overflow: false,
        };
        assert!(!auth_err.is_retryable());
        assert!(!auth_err.should_trip_circuit_breaker());
        assert!(!auth_err.is_context_overflow());

        let overflow = ModelCallError::NonRetryableClient {
            status: 400,
            detail: "maximum context length exceeded".into(),
            is_context_overflow: true,
        };
        assert!(!overflow.is_retryable());
        assert!(!overflow.should_trip_circuit_breaker());
        assert!(overflow.is_context_overflow());

        let open = ModelCallError::CircuitOpen {
            retry_after_secs: Some(45),
            message: "open".into(),
        };
        assert!(!open.is_retryable());
        assert!(!open.should_trip_circuit_breaker());

        let rl = ModelCallError::RateLimited {
            retry_after_ms: Some(1500),
        };
        assert!(rl.is_retryable());
        assert!(rl.should_trip_circuit_breaker());
        assert_eq!(rl.retry_after_ms(), Some(1500));
        assert_eq!(rl.retry_reason_tag(), "rate limit");
    }

    #[test]
    fn equal_jitter_backoff_stays_within_half_to_full_bound() {
        let base = Duration::from_millis(400);
        let max = Duration::from_secs(8);
        for attempt in 0..5 {
            let cap = base.saturating_mul(2u32.pow(attempt)).min(max);
            let min_bound = Duration::from_millis(cap.as_millis() as u64 / 2);
            for _ in 0..32 {
                let d = calculate_backoff(attempt, base, max);
                assert!(
                    d >= min_bound && d <= cap,
                    "attempt={attempt} d={d:?} cap={cap:?}"
                );
            }
        }
    }
}
