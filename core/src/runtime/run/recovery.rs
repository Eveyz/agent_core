//! Error recovery — retry, compact, escalate, or switch models.

use crate::client::ModelCallError;
use crate::error_recovery::RecoveryAction;
use crate::runtime::event::RunEvent;

use super::{RecoveryOutcome, Run};

impl Run {
    pub(super) async fn try_recover(&mut self, error: &anyhow::Error) -> RecoveryOutcome {
        let model_err = error.downcast_ref::<ModelCallError>();
        let action = self
            .recovery
            .determine_strategy_after_stream_phase(&self.recovery_ctx, model_err);
        match action {
            RecoveryAction::CompactContext { target_ratio } => {
                self.emit(RunEvent::Notice {
                    code: "context_compaction_retry".to_string(),
                    severity: "warning".to_string(),
                    recoverable: true,
                    message: format!(
                        "context too long; compacting to {:.0}% before retry",
                        target_ratio * 100.0
                    ),
                });
                self.force_compact(target_ratio).await;
                if self.cancel.is_cancelled() {
                    return RecoveryOutcome::GiveUp;
                }
                RecoveryOutcome::Retry
            }
            RecoveryAction::EscalateTokens { new_max_tokens } => {
                self.emit(RunEvent::Notice {
                    code: "max_tokens_escalation".to_string(),
                    severity: "info".to_string(),
                    recoverable: true,
                    message: format!("escalating max_tokens to {new_max_tokens}"),
                });
                self.client.set_max_tokens(new_max_tokens);
                self.recovery_ctx.max_tokens = new_max_tokens as usize;
                RecoveryOutcome::Retry
            }
            RecoveryAction::Retry { delay_ms, reason } => {
                self.emit(RunEvent::Notice {
                    code: "model_retry".to_string(),
                    severity: "warning".to_string(),
                    recoverable: true,
                    message: format!(
                        "Failed to connect to remote model ({}), retrying in {}s (attempt {}/{})",
                        reason.as_str(),
                        delay_ms / 1000,
                        self.recovery_ctx.attempt,
                        self.recovery.max_retries(),
                    ),
                });
                let turn_cancel = self.steering.turn_token();
                tokio::select! {
                    biased;
                    _ = self.cancel.cancelled() => return RecoveryOutcome::GiveUp,
                    _ = turn_cancel.cancelled() => return RecoveryOutcome::GiveUp,
                    _ = tokio::time::sleep(std::time::Duration::from_millis(delay_ms.min(30_000))) => {}
                }
                RecoveryOutcome::Retry
            }
            RecoveryAction::SwitchModel { model } => {
                self.emit(RunEvent::Notice {
                    code: "fallback_model".to_string(),
                    severity: "warning".to_string(),
                    recoverable: true,
                    message: format!("switching to fallback model: {model}"),
                });
                // Look up the new model config from the Brain's shared Config
                // and rebuild the client directly (no &mut self on Arc<Brain> needed).
                match self.brain.config.get_model(&model) {
                    Some(model_config) => {
                        let new_client = crate::client::OpenAIClient::new(model_config.clone());
                        let recovery_ctx = super::initial_recovery_context(&new_client.model);
                        self.client = new_client;
                        self.recovery_ctx = recovery_ctx;
                        tracing::info!(
                            model = %model,
                            "switched model mid-run, continuing"
                        );
                        RecoveryOutcome::Retry
                    }
                    None => {
                        tracing::error!(
                            model = %model,
                            "fallback model not found in config"
                        );
                        RecoveryOutcome::GiveUp
                    }
                }
            }
            RecoveryAction::Fail => RecoveryOutcome::GiveUp,
        }
    }
}
