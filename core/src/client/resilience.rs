use parking_lot::Mutex;
use rand::Rng;
use std::sync::Arc;
use std::time::{Duration, Instant};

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

    pub fn acquire_permit(&self) -> Result<(), String> {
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
                    return Err(format!(
                        "The AI provider is temporarily unavailable after repeated failures. Try again in about {secs}s."
                    ));
                }
                Err(
                    "The AI provider is temporarily unavailable after repeated failures. Try again in a minute."
                        .to_string(),
                )
            }
            CircuitState::HalfOpen => {
                // Only allow one probe request per reset window.
                if let Some(last_probe) = state.last_failure_time
                    && last_probe.elapsed() >= self.config.reset_timeout
                {
                    state.last_failure_time = Some(Instant::now());
                    return Ok(());
                }
                Err(
                    "The AI provider is recovering and a health probe is already in flight. Try again shortly."
                        .to_string(),
                )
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

pub fn calculate_backoff(attempt: u32, base_delay: Duration, max_delay: Duration) -> Duration {
    let factor = 2_u32.pow(attempt.min(6));
    let current_delay = base_delay.saturating_mul(factor);
    let current_delay = current_delay.min(max_delay);

    let millis = current_delay.as_millis() as u64;
    let jitter_millis = rand::thread_rng().gen_range(0..=millis.max(1));
    Duration::from_millis(jitter_millis)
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
}
