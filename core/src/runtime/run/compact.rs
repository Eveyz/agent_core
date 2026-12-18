//! Context compaction — lossless trim, semantic LLM rolling summary, and
//! deterministic drop/micro fallbacks (PLAN-0016+).

use crate::client::OpenAIClient;
use crate::context::{ContextEngine, usable_input_budget};
use crate::runtime::FileLedger;
use crate::types::Message;
use tokio_util::sync::CancellationToken;

use super::Run;

/// Minimum headroom required after Stage 1 (`trim_to_fit`) alone to skip
/// semantic compaction (avoids returning at 79.9% and re-triggering next turn).
const TRIM_ONLY_HEADROOM_RATIO: f64 = 0.70;

/// Outcome of an explicit / manual compaction pass (e.g. `/compact`).
#[derive(Debug, Clone)]
pub struct ManualCompactOutcome {
    pub strategy: String,
    pub tokens_before: usize,
    pub tokens_after: usize,
    pub compacted: bool,
}

/// Pure decision helper for `maybe_compact` so the threshold math can be
/// unit-tested in isolation (without constructing a full `Run`).
///
/// Returns the soft target token budget, or `None` when the context is under
/// the compaction threshold. Threshold and target are computed against the
/// usable input budget (`max_context - clamped max_output`), not the raw
/// context window.
fn compact_decision(
    max_context_tokens: usize,
    max_output_tokens: Option<usize>,
    current_tokens: usize,
    threshold_ratio: f64,
    target_ratio: f64,
) -> Option<usize> {
    let ratio = threshold_ratio.clamp(0.0, 1.0);
    let usable = usable_input_budget(max_context_tokens, max_output_tokens);
    let threshold = (usable as f64 * ratio) as usize;
    if current_tokens < threshold {
        return None;
    }
    Some((usable as f64 * target_ratio.clamp(0.0, ratio)) as usize)
}

fn compaction_threshold(
    max_context_tokens: usize,
    max_output_tokens: Option<usize>,
    threshold_ratio: f64,
) -> usize {
    let usable = usable_input_budget(max_context_tokens, max_output_tokens);
    (usable as f64 * threshold_ratio.clamp(0.0, 1.0)) as usize
}

fn compaction_stage_strategy(chunked: bool, trimmed: bool) -> Option<&'static str> {
    match (chunked, trimmed) {
        (true, true) => Some("chunked_drop+trim_to_fit"),
        (true, false) => Some("chunked_drop"),
        (false, true) => Some("trim_to_fit"),
        (false, false) => None,
    }
}

/// Compute the fraction of conversation tokens to summarize in order to bring
/// `current_tokens` down toward `target_tokens` in one clean cache-friendly pass.
fn summary_remove_fraction(
    current_tokens: usize,
    target_tokens: usize,
    conversation_tokens: usize,
) -> f64 {
    let needed = current_tokens.saturating_sub(target_tokens);
    if conversation_tokens == 0 {
        return 0.45;
    }
    (needed as f64 / conversation_tokens as f64).clamp(0.30, 0.70)
}

/// Parse a `TurnSummary` JSON payload from an LLM summarizer response, tolerating
/// wrapping markdown code fences (```` ```json ... ``` ````) or brief surrounding prose.
fn parse_turn_summary(raw: &str) -> Result<crate::compressor::TurnSummary, serde_json::Error> {
    let trimmed = raw.trim();
    if let Ok(parsed) = serde_json::from_str(trimmed) {
        return Ok(parsed);
    }
    let unfenced = strip_json_code_fence(trimmed);
    if let Ok(parsed) = serde_json::from_str(unfenced) {
        return Ok(parsed);
    }
    if let (Some(start), Some(end)) = (unfenced.find('{'), unfenced.rfind('}'))
        && end > start
    {
        return serde_json::from_str(&unfenced[start..=end]);
    }
    serde_json::from_str(unfenced)
}

fn strip_json_code_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let rest = rest
            .strip_prefix("json")
            .or_else(|| rest.strip_prefix("JSON"))
            .unwrap_or(rest)
            .trim_start_matches([' ', '\t', '\r', '\n']);
        let rest = rest.strip_suffix("```").unwrap_or(rest);
        return rest.trim();
    }
    trimmed
}

/// Run an explicit compaction pass on a standalone `ContextEngine` (used by
/// `/compact` both inside an active Run and from Tauri when a session is idle).
/// Never touches any external `full_transcript`.
pub async fn compact_context_now(
    context: &mut ContextEngine,
    client: &OpenAIClient,
    file_ledger: &FileLedger,
    focus: Option<&str>,
) -> ManualCompactOutcome {
    compact_context_now_with_cancel(context, client, file_ledger, focus, None).await
}

/// Cancellation-aware variant of [`compact_context_now`].
///
/// When `cancel` fires during the semantic LLM summary request, compaction aborts
/// immediately without waiting for the HTTP timeout or falling back to destructive
/// drop passes.
pub async fn compact_context_now_with_cancel(
    context: &mut ContextEngine,
    client: &OpenAIClient,
    file_ledger: &FileLedger,
    focus: Option<&str>,
    cancel: Option<&CancellationToken>,
) -> ManualCompactOutcome {
    let tokens_before = context.current_token_count();
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return ManualCompactOutcome {
            strategy: "cancelled".to_string(),
            tokens_before,
            tokens_after: tokens_before,
            compacted: false,
        };
    }
    let max_tokens = client.model.max_context_tokens;
    let max_output = client.model.max_tokens.map(|n| n as usize);
    let usable = usable_input_budget(max_tokens, max_output);

    // Quick deterministic cleanup first (snip / dedup / chunk) regardless of threshold.
    let mut trimmed = false;
    {
        let before_trim = context.current_token_count();
        let _ = context.trim_to_fit_with_budget(1);
        if context.current_token_count() < before_trim {
            trimmed = true;
        }
    }

    // Primary: semantic LLM rolling summary covering ~65% of older conversation tokens.
    if let Some(request) = context.prepare_summary_by_budget_with_focus(0.65, focus) {
        let messages = vec![
            Message::system("You are a precise context summarizer. Output valid JSON only."),
            Message::user(&request.prompt),
        ];
        let llm_res = match cancel {
            Some(token) => tokio::select! {
                biased;
                _ = token.cancelled() => {
                    let tokens_after = context.current_token_count();
                    return ManualCompactOutcome {
                        strategy: "cancelled".to_string(),
                        tokens_before,
                        tokens_after,
                        compacted: tokens_after < tokens_before,
                    };
                }
                res = client.chat_completion(&messages, &[]) => res,
            },
            None => client.chat_completion(&messages, &[]).await,
        };
        if let Ok((result_text, _)) = llm_res
            && let Ok(summary) = parse_turn_summary(&result_text)
        {
            context.apply_summary_with_ledger(request.split_index, &summary, file_ledger);
            let tokens_after = context.current_token_count();
            return ManualCompactOutcome {
                strategy: "llm_summary".to_string(),
                tokens_before,
                tokens_after,
                compacted: tokens_after < tokens_before,
            };
        }
    }

    if cancel.is_some_and(CancellationToken::is_cancelled) {
        let tokens_after = context.current_token_count();
        return ManualCompactOutcome {
            strategy: "cancelled".to_string(),
            tokens_before,
            tokens_after,
            compacted: tokens_after < tokens_before,
        };
    }

    // Fallback: deterministic chunked_drop + ledger preservation, then micro_compact.
    if !file_ledger.is_empty() {
        context.upsert_ledger_into_rolling_summary(file_ledger);
    }
    let soft_target = (usable as f64 * context.compressor.target_ratio).round() as usize;
    let manual_target = soft_target.min(tokens_before / 2);
    let keep_recent = context.compressor.gradient_keep_recent.min(4);
    let dropped = context.chunked_drop_to_target(manual_target, keep_recent) > 0;
    if dropped {
        context.strip_thinking_after_compact();
        if !file_ledger.is_empty() {
            context.upsert_ledger_into_rolling_summary(file_ledger);
        }
        let tokens_after = context.current_token_count();
        return ManualCompactOutcome {
            strategy: compaction_stage_strategy(true, trimmed)
                .unwrap_or("chunked_drop")
                .to_string(),
            tokens_before,
            tokens_after,
            compacted: tokens_after < tokens_before,
        };
    }

    if context.len() > 4 {
        let keep = (context.len() / 3).max(2);
        if context.micro_compact(keep).is_some() {
            if !file_ledger.is_empty() {
                context.upsert_ledger_into_rolling_summary(file_ledger);
            }
            let tokens_after = context.current_token_count();
            return ManualCompactOutcome {
                strategy: "micro_compact".to_string(),
                tokens_before,
                tokens_after,
                compacted: tokens_after < tokens_before,
            };
        }
    }

    let tokens_after = context.current_token_count();
    ManualCompactOutcome {
        strategy: if trimmed { "trim_to_fit" } else { "noop" }.to_string(),
        tokens_before,
        tokens_after,
        compacted: tokens_after < tokens_before,
    }
}

impl Run {
    /// Manual `/compact [focus]` triggered via `UserIntent::Compact`.
    pub(super) async fn manual_compact(&mut self, focus: Option<&str>) -> ManualCompactOutcome {
        let full_len_before = self.full_transcript.len();
        let outcome = compact_context_now_with_cancel(
            &mut self.context,
            &self.client,
            &self.file_ledger,
            focus,
            Some(&self.cancel),
        )
        .await;
        if outcome.compacted && !self.cancel.is_cancelled() {
            self.emit_context_compacted(
                &outcome.strategy,
                outcome.tokens_before,
                outcome.tokens_after,
            )
            .await;
        }
        debug_assert_eq!(
            self.full_transcript.len(),
            full_len_before,
            "manual compaction must not mutate full_transcript"
        );
        outcome
    }

    /// Compact strategy (Stage: Compact).
    ///
    /// Semantic-preserving, cache-friendly multi-tier pipeline:
    ///
    /// 1. **Lossless/low-loss trim (`trim_to_fit_with_budget`)**: snip oversized
    ///    tool results, dedup duplicates, merge old single-tool pairs against the
    ///    exact `usable_input_budget`. If this opens meaningful headroom (< 70%),
    ///    stop without discarding any turn semantics.
    /// 2. **LLM incremental structured summary (primary)**: summarize the oldest
    ///    turns covering `current → target` (~45% of usable budget) into a JSON
    ///    `TurnSummary` delta merged with prior `[RollingSummary]` + deterministic
    ///    `FileLedger`. One clean compaction creates a ~35% runway of cache hits
    ///    while preserving goals, decisions, facts, errors, and touched files.
    /// 3. **Chunked drop (fallback)**: zero-cost bulk drop with `FileLedger`
    ///    preserved if the LLM call/JSON parse fails or summary alone did not
    ///    bring usage below threshold.
    /// 4. **Micro-compact (last resort)**: atomic-group-safe truncation fallback.
    ///
    /// Compaction mutates only the in-memory model window (`context.messages`).
    /// The full transcript used for UI / SQLite persistence is never touched.
    pub(super) async fn maybe_compact(&mut self) {
        if self.cancel.is_cancelled() {
            return;
        }
        let full_len_before = self.full_transcript.len();
        let current = self.context.current_token_count();
        let max_tokens = self.client.model.max_context_tokens;
        let max_output = self.client.model.max_tokens.map(|n| n as usize);
        let usable = usable_input_budget(max_tokens, max_output);
        let context_len = self.context.len();
        let target_tokens = match compact_decision(
            max_tokens,
            max_output,
            current,
            self.context.compressor.auto_compact_threshold,
            self.context.compressor.target_ratio,
        ) {
            Some(target) => target,
            None => return, // under threshold — nothing to do
        };
        let threshold = compaction_threshold(
            max_tokens,
            max_output,
            self.context.compressor.auto_compact_threshold,
        );
        let trim_headroom = (usable as f64 * TRIM_ONLY_HEADROOM_RATIO) as usize;

        // Tier 1: Deterministic snip / dedup / chunk against the exact usable budget.
        let tokens_before_trim = self.context.current_token_count();
        let _result = self.context.trim_to_fit_with_budget(usable);
        let tokens_after_trim = self.context.current_token_count();
        let trimmed = tokens_after_trim < tokens_before_trim;

        if trimmed && tokens_after_trim < trim_headroom {
            tracing::info!(
                compact = "trim_to_fit",
                tokens_before = current,
                tokens_after = tokens_after_trim,
                "Deterministic trim_to_fit opened sufficient headroom"
            );
            self.emit_context_compacted("trim_to_fit", current, tokens_after_trim)
                .await;
            debug_assert_eq!(
                self.full_transcript.len(),
                full_len_before,
                "compaction must not mutate full_transcript"
            );
            return;
        }

        // Tier 2 (Primary): Semantic LLM incremental structured summary merged
        // with deterministic FileLedger so decisions, facts, errors, and touched
        // files survive compaction.
        let remove_fraction = summary_remove_fraction(
            tokens_after_trim,
            target_tokens,
            self.context.conversation_token_count(),
        );
        if let Some(request) = self.context.prepare_summary_by_budget(remove_fraction) {
            let messages = vec![
                Message::system("You are a precise context summarizer. Output valid JSON only."),
                Message::user(&request.prompt),
            ];
            let llm_res = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return,
                res = self.client.chat_completion(&messages, &[]) => res,
            };
            match llm_res {
                Ok((result_text, _)) => match parse_turn_summary(&result_text) {
                    Ok(summary) => {
                        self.context.apply_summary_with_ledger(
                            request.split_index,
                            &summary,
                            &self.file_ledger,
                        );
                        let tokens_after_llm = self.context.current_token_count();
                        tracing::info!(
                            compact = "llm_summary",
                            turns_summarized = request.turns_to_remove,
                            tokens_before = current,
                            tokens_after = tokens_after_llm,
                            "LLM semantic compact applied"
                        );
                        if tokens_after_llm < threshold {
                            self.emit_context_compacted("llm_summary", current, tokens_after_llm)
                                .await;
                            debug_assert_eq!(
                                self.full_transcript.len(),
                                full_len_before,
                                "compaction must not mutate full_transcript"
                            );
                            return;
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "LLM summary JSON parse failed; falling back to chunked_drop");
                    }
                },
                Err(e) => {
                    tracing::warn!(error = %e, "LLM summary call failed; falling back to chunked_drop");
                }
            }
        }

        if self.cancel.is_cancelled() {
            return;
        }

        // Tier 3 (Fallback): Zero-cost chunked_drop preserving FileLedger in RollingSummary.
        if !self.file_ledger.is_empty() {
            self.context
                .upsert_ledger_into_rolling_summary(&self.file_ledger);
        }
        let chunked = self
            .context
            .chunked_drop_to_target(target_tokens, self.context.compressor.gradient_keep_recent)
            > 0;
        if chunked {
            self.context.strip_thinking_after_compact();
            if !self.file_ledger.is_empty() {
                self.context
                    .upsert_ledger_into_rolling_summary(&self.file_ledger);
            }
        }

        let tokens_after_drop = self.context.current_token_count();
        if tokens_after_drop < threshold {
            let strategy = compaction_stage_strategy(chunked, trimmed).unwrap_or("llm_summary");
            tracing::info!(
                compact = strategy,
                tokens_before = current,
                tokens_after = tokens_after_drop,
                "Fallback context compact brought usage below threshold"
            );
            self.emit_context_compacted(strategy, current, tokens_after_drop)
                .await;
            debug_assert_eq!(
                self.full_transcript.len(),
                full_len_before,
                "compaction must not mutate full_transcript"
            );
            return;
        }

        // Tier 4 (Last resort): Atomic-group-safe micro_compact.
        self.fallback_micro_compact(context_len, current, full_len_before)
            .await;
    }

    /// Force compaction of the oldest turns regardless of current token count.
    /// Used by the recovery path when the provider returns a context-too-long
    /// error. Runs trim → LLM summary → chunked_drop → micro_compact so recovery
    /// is guaranteed to shrink the window even when the LLM call fails or the
    /// estimate underestimated provider tokens. Does not touch `full_transcript`.
    pub(super) async fn force_compact(&mut self, target_ratio: f64) {
        if self.cancel.is_cancelled() {
            return;
        }
        let full_len_before = self.full_transcript.len();
        let tokens_before = self.context.current_token_count();
        let max_tokens = self.client.model.max_context_tokens;
        let max_output = self.client.model.max_tokens.map(|n| n as usize);
        let usable = usable_input_budget(max_tokens, max_output);

        // 1. Free immediate shrink: snip / dedup / chunk without threshold gate.
        let _ = self.context.trim_to_fit_with_budget(1);

        if !self.file_ledger.is_empty() {
            self.context
                .upsert_ledger_into_rolling_summary(&self.file_ledger);
        }

        // 2. Semantic LLM summary removing at least 35% (and up to 75%) of conversation.
        let remove_fraction = (1.0 - target_ratio).clamp(0.35, 0.75);
        if let Some(request) = self.context.prepare_summary_by_budget(remove_fraction) {
            let messages = vec![
                Message::system("You are a precise context summarizer. Output valid JSON only."),
                Message::user(&request.prompt),
            ];
            let llm_res = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return,
                res = self.client.chat_completion(&messages, &[]) => res,
            };
            if let Ok((result_text, _)) = llm_res
                && let Ok(summary) = parse_turn_summary(&result_text)
            {
                self.context.apply_summary_with_ledger(
                    request.split_index,
                    &summary,
                    &self.file_ledger,
                );
                let tokens_after = self.context.current_token_count();
                if tokens_after < tokens_before {
                    self.emit_context_compacted("llm_summary", tokens_before, tokens_after)
                        .await;
                    debug_assert_eq!(self.full_transcript.len(), full_len_before);
                    return;
                }
            }
        }

        if self.cancel.is_cancelled() {
            return;
        }

        // 3. Fallback: chunked_drop_to_target so we always make real progress.
        let target_tokens = ((usable as f64 * target_ratio.clamp(0.25, 0.65)) as usize)
            .min(tokens_before.saturating_mul(2) / 3);
        let dropped = self.context.chunked_drop_to_target(
            target_tokens,
            self.context.compressor.gradient_keep_recent.min(4),
        ) > 0;
        if dropped {
            self.context.strip_thinking_after_compact();
            if !self.file_ledger.is_empty() {
                self.context
                    .upsert_ledger_into_rolling_summary(&self.file_ledger);
            }
            let tokens_after = self.context.current_token_count();
            if tokens_after < tokens_before {
                self.emit_context_compacted("chunked_drop", tokens_before, tokens_after)
                    .await;
                debug_assert_eq!(self.full_transcript.len(), full_len_before);
                return;
            }
        }

        // 4. Last resort: micro_compact.
        self.fallback_micro_compact(self.context.len(), tokens_before, full_len_before)
            .await;
    }

    async fn fallback_micro_compact(
        &mut self,
        context_len: usize,
        tokens_before: usize,
        full_len_before: usize,
    ) {
        self.context.micro_compact(context_len.max(4) / 3);
        if !self.file_ledger.is_empty() {
            self.context
                .upsert_ledger_into_rolling_summary(&self.file_ledger);
        }
        self.emit_context_compacted(
            "micro_compact",
            tokens_before,
            self.context.current_token_count(),
        )
        .await;
        debug_assert_eq!(self.full_transcript.len(), full_len_before);
        self.refresh_usage_snapshot_only();
    }

    async fn emit_context_compacted(
        &mut self,
        strategy: &str,
        tokens_before: usize,
        tokens_after: usize,
    ) {
        // Compaction resets the cached prefix anyway; promote any mid-Run Core
        // Memory updates into the fresh Stable prefix on the next turn.
        self.baseline_core_memory = None;
        // Publish the new snapshot before the event. The frontend refreshes
        // usage as soon as it receives ContextCompacted.
        self.refresh_usage_snapshot_only();
        self.persist_model_window_checkpoint().await;
        self.emit(crate::runtime::event::RunEvent::ContextCompacted {
            summary: format!(
                "{strategy}: {tokens_before} → {tokens_after} tokens (model window only; full transcript unchanged)"
            ),
            strategy: Some(strategy.to_string()),
            tokens_before: Some(tokens_before),
            tokens_after: Some(tokens_after),
        });
    }

    async fn persist_model_window_checkpoint(&self) {
        let (Some(session_manager), Some(session_id)) =
            (self.session_manager.clone(), self.session_id.clone())
        else {
            return;
        };
        let model_id = self.client.model.model_id.clone();
        let prompt_id = self.prompt_id.clone();
        let full_transcript = self.full_transcript.clone();
        let source_prefix_sha256 = self.transcript_hasher.finalize_hex();
        let model_window = self.context.raw_messages().to_vec();
        self.model_window_dirty
            .store(true, std::sync::atomic::Ordering::Release);
        // Invalidate queued snapshot writers before taking the shared lock.
        // Never overwrite the terminal sentinel (`u64::MAX`).
        let Ok(prev_gen) = self.session_snapshot_gen.fetch_update(
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
            |g| if g == u64::MAX { None } else { Some(g + 1) },
        ) else {
            return;
        };
        let generation = prev_gen + 1;
        let gen_arc = self.session_snapshot_gen.clone();
        let snapshot_lock = self.session_snapshot_lock.clone();
        let dirty_flag = self.model_window_dirty.clone();
        let usage_snap = self.usage_snapshot.read().clone();
        match tokio::task::spawn_blocking(move || {
            let _guard = snapshot_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if gen_arc.load(std::sync::atomic::Ordering::SeqCst) != generation {
                return Ok(false);
            }
            session_manager.save_live_model_window_checkpoint_arc(
                &session_id,
                prompt_id.as_deref(),
                &model_id,
                &full_transcript,
                &model_window,
                Some(&source_prefix_sha256),
            )?;
            let _ = session_manager.save_usage_snapshot(&session_id, &usage_snap);
            dirty_flag.store(false, std::sync::atomic::Ordering::Release);
            Ok::<bool, anyhow::Error>(true)
        })
        .await
        {
            Ok(Ok(true)) => {
                // Checkpoint is now durable in SQLite; release the temporary
                // duplicate copy of the model window in production builds.
                if !cfg!(test) {
                    let mut mw = self.model_window_snapshot.write();
                    mw.clear();
                    mw.shrink_to_fit();
                }
            }
            Ok(Ok(false)) => {}
            Ok(Err(error)) => {
                tracing::warn!(%error, "failed to persist compacted model window");
            }
            Err(error) => {
                tracing::warn!(%error, "model-window checkpoint task failed");
            }
        }
    }

    /// Update the Context Usage ring without rewriting the full-transcript snapshot.
    fn refresh_usage_snapshot_only(&self) {
        *self.usage_snapshot.write() = self.context.usage_snapshot();
        *self.model_window_snapshot.write() = self.context.raw_messages().to_vec();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compressor::{ROLLING_SUMMARY_PREFIX, SummaryFiles, TurnSummary};
    use crate::context::ContextEngine;
    use crate::types::Role;

    #[test]
    fn test_compact_decision_returns_none_under_threshold() {
        // 500 tokens vs 10000 max — well below the 80% threshold.
        assert_eq!(compact_decision(10_000, None, 500, 0.8, 0.2), None);
    }

    #[test]
    fn test_compact_decision_returns_none_at_exactly_threshold_minus_one() {
        // 7999 tokens vs 8000 threshold — returns None at strictly-below.
        assert_eq!(compact_decision(10_000, None, 7999, 0.8, 0.2), None);
    }

    #[test]
    fn test_compact_decision_triggers_at_threshold() {
        // exactly 80% → triggers chunked_drop
        assert_eq!(compact_decision(10_000, None, 8_000, 0.8, 0.2), Some(2_000));
    }

    #[test]
    fn test_compact_decision_uses_configured_soft_target() {
        assert_eq!(
            compact_decision(256_000, None, 322_723, 0.8, 0.2),
            Some(51_200)
        );
    }

    #[test]
    fn compact_decision_reserves_clamped_max_output() {
        // 256K context + 128K output → reserve min(128K, 30% of 256K=76.8K) = 76800
        // usable = 256000 - 76800 = 179200; threshold = 80% = 143360; target = 20% = 35840
        assert_eq!(
            compact_decision(256_000, Some(128_000), 143_360, 0.8, 0.2),
            Some(35_840)
        );
        assert_eq!(
            compact_decision(256_000, Some(128_000), 143_359, 0.8, 0.2),
            None
        );
    }

    #[test]
    fn usable_input_budget_clamps_huge_max_output() {
        // 1M context + 384K output → reserve only 30% (300K), not full 384K
        assert_eq!(usable_input_budget(1_000_000, Some(384_000)), 700_000);
        assert_eq!(usable_input_budget(64_000, Some(8_192)), 64_000 - 8_192);
        assert_eq!(usable_input_budget(10_000, None), 10_000);
    }

    #[test]
    fn compaction_stage_reports_trim_only_with_final_count() {
        assert_eq!(compaction_stage_strategy(false, true), Some("trim_to_fit"));
    }

    #[test]
    fn compaction_stage_reports_chunked_then_trim_as_one_final_stage() {
        assert_eq!(
            compaction_stage_strategy(true, true),
            Some("chunked_drop+trim_to_fit")
        );
    }

    /// Dual-track invariant: chunked_drop + apply_summary shrink the model
    /// window but leave a parallel full transcript untouched.
    #[test]
    fn dual_track_compact_leaves_full_transcript_intact() {
        let mut full: Vec<Message> = Vec::new();
        let mut engine = ContextEngine::new("identity", 200_000);

        let push = |full: &mut Vec<Message>, engine: &mut ContextEngine, msg: Message| {
            full.push(msg.clone());
            engine.add(msg);
        };

        for i in 0..8 {
            push(
                &mut full,
                &mut engine,
                Message::user(&format!("user turn {i}")),
            );
            push(
                &mut full,
                &mut engine,
                Message::assistant(&format!("assistant reply {i}")),
            );
        }

        let full_len_before = full.len();
        let first_user = full[0].content.clone();
        let model_len_before = engine.len();
        assert_eq!(full_len_before, model_len_before);

        let dropped = engine.chunked_drop(6);
        assert!(dropped > 0);
        assert!(engine.len() < model_len_before);
        assert_eq!(
            full.len(),
            full_len_before,
            "chunked_drop must not touch full"
        );
        assert_eq!(full[0].content, first_user);

        let summary = TurnSummary {
            decisions: vec!["keep going".into()],
            files: SummaryFiles::default(),
            facts: vec!["fact".into()],
            ..Default::default()
        };
        let split = engine.len().saturating_sub(2).max(1);
        // Summarize whatever is still in the model window front.
        if engine.len() > 2 {
            let num_turns = 1;
            engine.apply_summary(1.min(split), &summary, num_turns);
            assert!(
                engine.raw_messages().iter().any(|m| {
                    m.role == Role::User
                        && m.content
                            .as_deref()
                            .is_some_and(|c| c.contains(ROLLING_SUMMARY_PREFIX))
                }),
                "summary lives only in the model window"
            );
            assert!(crate::compressor::is_valid_message_topology(
                engine.raw_messages()
            ));
        }

        assert_eq!(
            full.len(),
            full_len_before,
            "full transcript must survive summary compact"
        );
        assert_eq!(full[0].content, first_user);
        assert!(
            !full.iter().any(|m| {
                m.content
                    .as_deref()
                    .is_some_and(|c| c.contains(ROLLING_SUMMARY_PREFIX))
            }),
            "summary must never appear in the full transcript"
        );
    }

    #[test]
    fn parse_turn_summary_accepts_plain_fenced_and_wrapped_json() {
        let plain = r#"{"decisions":["use WAL"],"facts":["sqlite"],"open_items":[]}"#;
        let s1 = parse_turn_summary(plain).expect("plain JSON");
        assert_eq!(s1.decisions, vec!["use WAL"]);

        let fenced =
            "```json\n{\"decisions\":[\"keep prefix\"],\"facts\":[],\"open_items\":[]}\n```";
        let s2 = parse_turn_summary(fenced).expect("fenced JSON");
        assert_eq!(s2.decisions, vec!["keep prefix"]);

        let wrapped = "Here is the JSON summary:\n```JSON\n{\"decisions\":[\"split module\"],\"facts\":[\"ok\"]}\n```\nDone.";
        let s3 = parse_turn_summary(wrapped).expect("wrapped JSON");
        assert_eq!(s3.decisions, vec!["split module"]);
        assert_eq!(s3.facts, vec!["ok"]);
    }

    #[test]
    fn summary_remove_fraction_clamps_reasonably() {
        // 80K -> 45K out of 75K conv = 35/75 = 0.466
        let f = summary_remove_fraction(80_000, 45_000, 75_000);
        assert!(f > 0.45 && f < 0.48, "f={f}");
        // Huge overrun clamps to 0.70
        assert!((summary_remove_fraction(200_000, 40_000, 100_000) - 0.70).abs() < 1e-6);
        // Small delta clamps up to 0.30
        assert!((summary_remove_fraction(81_000, 79_000, 80_000) - 0.30).abs() < 1e-6);
    }

    #[test]
    fn trim_to_fit_with_budget_engages_at_usable_input_budget_not_raw_window() {
        // 10K raw window + 3K max_output -> usable = 7K -> 80% threshold = 5.6K.
        // Push ~6.5K tokens (above usable*0.8=5.6K, below raw*0.8=8K) with duplicate tool outputs.
        let mut engine = ContextEngine::new("id", 10_000);
        let payload = "alpha beta gamma delta ".repeat(500);
        engine.add(Message::user("turn 1"));
        engine.add(Message::tool(
            "c1".into(),
            payload.clone(),
            Some("grep".into()),
        ));
        engine.add(Message::tool(
            "c2".into(),
            payload.clone(),
            Some("grep".into()),
        ));
        engine.add(Message::tool(
            "c3".into(),
            payload.clone(),
            Some("grep".into()),
        ));
        engine.add(Message::user("turn 2"));
        engine.add(Message::assistant("working"));

        let before = engine.current_token_count();
        let usable = usable_input_budget(10_000, Some(3_000));
        assert!(
            before >= (usable as f64 * 0.8) as usize,
            "before={before}, usable={usable}"
        );
        assert!(
            before < 8_000,
            "before={before} should be below raw 80% to prove bug fix"
        );

        let res = engine.trim_to_fit_with_budget(usable);
        assert!(
            res.stages_ran.contains(&"dedupCompact"),
            "stages={:?}",
            res.stages_ran
        );
        assert!(res.tokens_after < before);
    }

    #[tokio::test]
    async fn compact_context_now_with_cancel_aborts_slow_llm_call_immediately() {
        use crate::eval::mock_llm::{MockScript, MockStep, start_mock_server};

        let mock = start_mock_server(MockScript {
            steps: vec![MockStep::DelayedText {
                text: r#"{"decisions":[],"facts":[]}"#.into(),
                delay_ms: 10_000,
            }],
        })
        .await
        .unwrap();

        let model = crate::config::ModelConfig {
            name: "mock".into(),
            model_id: "mock".into(),
            base_url: mock.base_url.clone(),
            api_key: "test".into(),
            max_context_tokens: 10_000,
            ..Default::default()
        };
        let client = OpenAIClient::new(model);
        let mut engine = ContextEngine::new("id", 10_000);
        for i in 0..8 {
            engine.add(Message::user(&format!(
                "turn {i} {}",
                "payload ".repeat(60)
            )));
            engine.add(Message::assistant(&format!(
                "reply {i} {}",
                "detail ".repeat(60)
            )));
        }
        let len_before = engine.len();
        let ledger = FileLedger::new();
        let token = CancellationToken::new();
        let trigger = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            trigger.cancel();
        });

        let start = std::time::Instant::now();
        let outcome =
            compact_context_now_with_cancel(&mut engine, &client, &ledger, None, Some(&token))
                .await;
        let elapsed = start.elapsed();

        assert_eq!(outcome.strategy, "cancelled");
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "compaction should cancel immediately, took {:?}",
            elapsed
        );
        assert_eq!(
            engine.len(),
            len_before,
            "cancelled compaction must not run destructive fallback drops"
        );
        mock.shutdown().await;
    }
}
