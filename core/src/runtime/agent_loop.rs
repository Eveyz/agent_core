//! Shared turn-loop body for Interactive (`Run`) and Nested (`Subagent`).
//!
//! The adapters keep different identity (FSM, mailbox, transcript, recursion).
//! Compact, SSE collection, and stream retry live here so they are fixed once.

use anyhow::Result;
use futures::StreamExt;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

use crate::client::streaming::{TokenAccumulator, ToolCallAccumulator, ToolPreparingNotify};
use crate::client::{ClientCacheHint, ModelCallError, OpenAIClient};
use crate::context::Context;
use crate::types::{
    CacheUsage, Message, MessageDelta, ReasoningState, StreamEvent, ToolCall, ToolDefinition,
    ToolExecutionMode,
};

const LATENCY_GAP_WARN_MS: u64 = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactMode {
    DualTranscript,
    TrimToFit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopPolicy {
    pub compact: CompactMode,
    pub recovery: bool,
    pub tool_mode: ToolExecutionMode,
    pub ask_user: bool,
    pub steering: bool,
}

impl LoopPolicy {
    pub fn interactive() -> Self {
        Self {
            compact: CompactMode::DualTranscript,
            recovery: true,
            tool_mode: ToolExecutionMode::Parallel,
            ask_user: true,
            steering: true,
        }
    }

    pub fn nested() -> Self {
        Self {
            compact: CompactMode::TrimToFit,
            recovery: false,
            tool_mode: ToolExecutionMode::Parallel,
            ask_user: false,
            steering: false,
        }
    }

    pub fn max_stream_attempts(&self) -> u32 {
        if self.recovery { 4 } else { 3 }
    }

    pub fn stream_idle_timeout(&self) -> Option<Duration> {
        Some(Duration::from_secs(90))
    }

    pub fn request_backoff_base_ms(&self) -> u64 {
        if self.recovery { 400 } else { 300 }
    }

    pub fn stream_backoff_base_ms(&self) -> u64 {
        400
    }

    pub fn max_backoff_ms(&self) -> u64 {
        8_000
    }

    pub fn reject_empty_response(&self) -> bool {
        self.recovery
    }

    pub fn latency_trace(&self) -> bool {
        self.recovery
    }
}

/// Accumulated streaming text/thinking while a model call is in flight.
#[derive(Debug, Clone, Default)]
pub struct StreamPartial {
    pub text: String,
    pub thinking: String,
    pub message_id: Option<String>,
}

impl StreamPartial {
    pub fn merge_attempt(&mut self, attempt: &StreamPartial) {
        if attempt.text.len() > self.text.len() {
            self.text.clone_from(&attempt.text);
        }
        if attempt.thinking.len() > self.thinking.len() {
            self.thinking.clone_from(&attempt.thinking);
        }
        if attempt.message_id.is_some() {
            self.message_id.clone_from(&attempt.message_id);
        }
    }

    pub fn recoverable_text(&self) -> String {
        crate::hygiene::wrap_thinking(&self.thinking, &self.text)
    }
}

/// Result of one successful model stream collection.
#[derive(Debug, Clone)]
pub struct CollectedStream {
    pub text: String,
    pub thinking: String,
    pub tool_calls: Vec<ToolCall>,
    pub message_id: String,
    pub cache_usage: CacheUsage,
    pub reasoning_blob: ReasoningState,
    pub output_tokens: u64,
    pub generation_ms: u64,
    pub tokens_per_sec: f64,
}

pub struct StreamCallbacks<'a> {
    pub on_delta: &'a (dyn Fn(&str, MessageDelta) + Send + Sync),
    pub on_tool_preparing: Option<&'a (dyn Fn(ToolPreparingNotify) + Send + Sync)>,
    pub on_partial: Option<&'a (dyn Fn(&StreamPartial) + Send + Sync)>,
}

pub struct ModelCall<'a> {
    pub client: &'a OpenAIClient,
    pub policy: LoopPolicy,
    pub messages: Vec<Message>,
    pub tools: &'a [ToolDefinition],
    pub cache_hint: Option<ClientCacheHint>,
    pub required_tool: Option<&'a str>,
    pub lifetime_cancel: Option<CancellationToken>,
    pub turn_cancel: Option<CancellationToken>,
    pub callbacks: StreamCallbacks<'a>,
    pub on_retry: Option<&'a (dyn Fn(u32, u64, &str) + Send + Sync)>,
    pub on_stream_open: Option<&'a (dyn Fn() + Send + Sync)>,
}

/// Compact stage of the shared turn body. Dual-transcript compaction stays
/// in Interactive; Nested runs lossless trim followed by atomic-group-safe
/// drop / micro-compact so long single-turn subagents never silently overflow.
pub fn apply_compact(policy: LoopPolicy, context: &mut Context) {
    apply_compact_with_output_budget(policy, context, None);
}

/// Like [`apply_compact`], reserving `max_output_tokens` headroom via the
/// shared [`crate::context::usable_input_budget`] formula.
pub fn apply_compact_with_output_budget(
    policy: LoopPolicy,
    context: &mut Context,
    max_output_tokens: Option<usize>,
) {
    match policy.compact {
        CompactMode::TrimToFit => {
            let usable = crate::context::usable_input_budget(
                context.max_tokens(),
                max_output_tokens,
            );
            let threshold =
                (usable as f64 * context.compressor.auto_compact_threshold) as usize;
            // O(1) fast path: when under threshold, skip compaction pipeline completely.
            if context.current_token_count() < threshold {
                return;
            }
            let _ = context.trim_to_fit_with_budget(usable);
            if context.current_token_count() >= threshold {
                let target = (usable as f64 * context.compressor.target_ratio) as usize;
                let dropped = context.chunked_drop_to_target(target, 4);
                if dropped > 0 {
                    context.strip_thinking_after_compact();
                }
            }
            if context.current_token_count() >= threshold {
                let _ = context.micro_compact(4);
            }
        }
        CompactMode::DualTranscript => {}
    }
}

/// Some reasoning-heavy models put the final answer in `reasoning_content`
/// with an empty `content` field. Promote thinking → text so callers see it.
pub fn promote_thinking_to_text(text: &mut String, thinking: &mut String) -> bool {
    if text.trim().is_empty() && !thinking.trim().is_empty() {
        *text = thinking.trim().to_string();
        thinking.clear();
        true
    } else {
        false
    }
}

/// Join an interrupted attempt's checkpoint prefix with a continuation stream,
/// deduplicating any overlapping boundary substring if the model repeated its
/// last few characters after `inject_stream_retry_hint`.
fn join_continuation(prefix: &str, continuation: &str) -> String {
    if prefix.is_empty() {
        return continuation.to_string();
    }
    if continuation.is_empty() {
        return prefix.to_string();
    }
    if continuation.starts_with(prefix) {
        return continuation.to_string();
    }
    let max_overlap_bytes = prefix.len().min(continuation.len()).min(256);
    let mut best_overlap = 0usize;
    for byte_len in 1..=max_overlap_bytes {
        let prefix_start = prefix.len() - byte_len;
        if !prefix.is_char_boundary(prefix_start) || !continuation.is_char_boundary(byte_len) {
            continue;
        }
        if &prefix[prefix_start..] == &continuation[..byte_len] {
            best_overlap = byte_len;
        }
    }
    let mut merged = String::with_capacity(prefix.len() + continuation.len() - best_overlap);
    merged.push_str(prefix);
    merged.push_str(&continuation[best_overlap..]);
    merged
}

fn merge_continuation_into_collected(checkpoint: &StreamPartial, collected: &mut CollectedStream) {
    if !checkpoint.text.is_empty() {
        collected.text = join_continuation(&checkpoint.text, &collected.text);
    }
    if !checkpoint.thinking.is_empty() {
        collected.thinking = join_continuation(&checkpoint.thinking, &collected.thinking);
    }
}

/// Model stage: open an SSE stream, collect it, retry on transient failure or
/// mid-stream drop under a single unified retry budget (no nested client retries).
pub async fn run_model_phase(call: ModelCall<'_>) -> Result<CollectedStream> {
    let mut retry_checkpoint = StreamPartial::default();
    let max_attempts = call.policy.max_stream_attempts();
    let base_prepared = call.client.prepare_stream_request(
        &call.messages,
        call.tools,
        call.cache_hint.clone(),
        call.required_tool,
    )?;

    for attempt in 0..max_attempts {
        check_cancel(call.lifetime_cancel.as_ref(), call.turn_cancel.as_ref())?;

        let retry_messages;
        let continuation_prepared;
        let used_continuation: bool;
        let (attempt_messages, prepared): (&[Message], &crate::client::PreparedStreamRequest) =
            if retry_checkpoint.thinking.is_empty() && retry_checkpoint.text.is_empty() {
                used_continuation = false;
                (&call.messages, &base_prepared)
            } else {
                used_continuation = true;
                let mut msgs = call.messages.clone();
                crate::hygiene::inject_stream_retry_hint(
                    &mut msgs,
                    &retry_checkpoint.thinking,
                    &retry_checkpoint.text,
                );
                continuation_prepared = call.client.prepare_stream_request(
                    &msgs,
                    call.tools,
                    call.cache_hint.clone(),
                    call.required_tool,
                )?;
                retry_messages = msgs;
                (&retry_messages, &continuation_prepared)
            };

        let mut attempt_partial = StreamPartial::default();
        let lifetime = call.lifetime_cancel.clone();
        let turn = call.turn_cancel.clone();
        let is_final_attempt = attempt + 1 >= max_attempts;
        let stream_res = tokio::select! {
            biased;
            _ = async {
                match &lifetime {
                    Some(token) => token.cancelled().await,
                    None => std::future::pending().await,
                }
            } => anyhow::bail!("aborted"),
            _ = async {
                match &turn {
                    Some(token) => token.cancelled().await,
                    None => std::future::pending().await,
                }
            } => anyhow::bail!("interrupted by user steer"),
            result = call.client.open_stream_attempt(
                prepared,
                attempt_messages,
                call.tools,
                call.cache_hint.clone(),
                call.required_tool,
                is_final_attempt,
            ) => result,
        };

        let collected: Result<CollectedStream> = match stream_res {
            Ok(stream) => {
                if let Some(on_open) = call.on_stream_open {
                    on_open();
                }
                match collect_model_stream(
                    stream,
                    &mut attempt_partial,
                    StreamCollectOptions {
                        lifetime_cancel: call.lifetime_cancel.clone(),
                        turn_cancel: call.turn_cancel.clone(),
                        idle_timeout: call.policy.stream_idle_timeout(),
                        latency_trace: call.policy.latency_trace(),
                    },
                    &call.callbacks,
                )
                .await
                {
                    Ok(mut r) => {
                        if call.policy.reject_empty_response()
                            && r.text.is_empty()
                            && r.tool_calls.is_empty()
                            && (!used_continuation || retry_checkpoint.text.is_empty())
                        {
                            Err(anyhow::Error::new(ModelCallError::EmptyResponse))
                        } else {
                            if used_continuation {
                                merge_continuation_into_collected(&retry_checkpoint, &mut r);
                            }
                            Ok(r)
                        }
                    }
                    Err(e) => {
                        retry_checkpoint.merge_attempt(&attempt_partial);
                        if let Some(on_partial) = call.callbacks.on_partial {
                            on_partial(&retry_checkpoint);
                        }
                        if cancelled(call.lifetime_cancel.as_ref()) {
                            anyhow::bail!("aborted");
                        }
                        if cancelled(call.turn_cancel.as_ref()) {
                            anyhow::bail!("interrupted by user steer");
                        }
                        Err(anyhow::Error::new(ModelCallError::StreamInterrupted {
                            detail: e.to_string(),
                        }))
                    }
                }
            }
            Err(e) => Err(e),
        };

        match collected {
            Ok(r) => {
                call.client.record_stream_success();
                return Ok(r);
            }
            Err(err) => {
                retry_checkpoint.merge_attempt(&attempt_partial);
                if let Some(on_partial) = call.callbacks.on_partial {
                    on_partial(&retry_checkpoint);
                }

                let model_err = err.downcast_ref::<ModelCallError>();
                let is_retryable = model_err.map_or(true, ModelCallError::is_retryable);
                tracing::warn!(
                    attempt,
                    retryable = is_retryable,
                    error = %err,
                    "stream attempt failed"
                );

                // Non-retryable client errors (400/401/403/404/422, context overflow)
                // and locally open circuit breakers MUST fail fast with 0 wasted retries
                // and must NOT record a circuit-breaker failure.
                if !is_retryable {
                    return Err(err);
                }

                if is_final_attempt {
                    // Record exactly ONE circuit-breaker failure for the entire
                    // exhausted turn instead of once per retry attempt.
                    call.client.record_stream_failure(&err);
                    return Err(err);
                }

                let base = Duration::from_millis(
                    if matches!(model_err, Some(ModelCallError::StreamInterrupted { .. })) {
                        call.policy.stream_backoff_base_ms()
                    } else {
                        call.policy.request_backoff_base_ms()
                    },
                );
                let max_d = Duration::from_millis(call.policy.max_backoff_ms());
                let delay_ms = model_err
                    .and_then(ModelCallError::retry_after_ms)
                    .map(|ms| ms.clamp(200, 15_000))
                    .unwrap_or_else(|| {
                        crate::client::resilience::calculate_backoff(attempt, base, max_d)
                            .as_millis() as u64
                    });
                let reason = model_err
                    .map(ModelCallError::retry_reason_tag)
                    .unwrap_or_else(|| "network error".to_string());
                if let Some(on_retry) = call.on_retry {
                    on_retry(attempt, delay_ms, &reason);
                }
                tokio::select! {
                    biased;
                    _ = async {
                        match &call.lifetime_cancel {
                            Some(token) => token.cancelled().await,
                            None => std::future::pending().await,
                        }
                    } => anyhow::bail!("aborted"),
                    _ = async {
                        match &call.turn_cancel {
                            Some(token) => token.cancelled().await,
                            None => std::future::pending().await,
                        }
                    } => anyhow::bail!("interrupted by user steer"),
                    _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
                }
            }
        }
    }

    Err(anyhow::Error::new(ModelCallError::Network {
        detail: "exhausted stream retry attempts".to_string(),
        is_timeout: false,
    }))
}

pub struct StreamCollectOptions {
    pub lifetime_cancel: Option<CancellationToken>,
    pub turn_cancel: Option<CancellationToken>,
    pub idle_timeout: Option<Duration>,
    pub latency_trace: bool,
}

/// Collect one SSE stream into text / thinking / tool calls.
/// Maximum time to wait for a trailing usage chunk / `[DONE]` after a
/// `finish_reason` chunk without inline usage. Normal OpenAI/OpenRouter/vLLM
/// streams deliver the usage chunk within milliseconds; this cap prevents a
/// broken proxy that omits `[DONE]` from stalling the turn.
const TRAILING_USAGE_GRACE: Duration = Duration::from_secs(2);

fn merge_cache_usage(dst: &mut CacheUsage, hit: Option<u64>, miss: Option<u64>) {
    let hit_tokens = hit.unwrap_or(0);
    let miss_tokens = miss.unwrap_or(0);
    // Preserve prior non-zero usage (e.g. Anthropic `message_start`) if a later
    // delta reports zero input/cache tokens.
    if hit_tokens + miss_tokens > 0 || dst.total() == 0 {
        dst.hit_tokens = hit_tokens;
        dst.miss_tokens = miss_tokens;
    }
}

pub async fn collect_model_stream(
    stream: impl futures::Stream<Item = Result<StreamEvent>>,
    partial: &mut StreamPartial,
    opts: StreamCollectOptions,
    callbacks: &StreamCallbacks<'_>,
) -> Result<CollectedStream> {
    tracing::debug!("LATENCY: collect_stream start");
    let stream_t0 = Instant::now();
    let mut text_buffer = String::new();
    let mut thinking_buffer = String::new();
    let mut reasoning_blob = ReasoningState::default();
    let mut accumulator = ToolCallAccumulator::new();
    let mut has_tool_calls = false;
    let mut cache_usage = CacheUsage::default();
    let mut tokens = TokenAccumulator::new();
    let message_id = uuid::Uuid::new_v4().to_string();
    partial.message_id = Some(message_id.clone());

    let mut first_event_ms: Option<u64> = None;
    let mut first_output_ms: Option<u64> = None;
    let mut last_output_ms: Option<u64> = None;
    let mut provider_output_tokens: Option<u64> = None;
    let mut first_thinking_ms: Option<u64> = None;
    let mut last_thinking_ms: Option<u64> = None;
    let mut first_text_ms: Option<u64> = None;
    let mut last_text_ms: Option<u64> = None;
    let mut first_tool_ms: Option<u64> = None;
    let mut first_tool_name: Option<String> = None;
    let mut first_preparing_ms: Option<u64> = None;
    let mut last_tool_delta_ms: Option<u64> = None;
    let mut tool_delta_count: u64 = 0;
    let mut thinking_delta_count: u64 = 0;
    let mut text_delta_count: u64 = 0;
    let mut last_event_at = stream_t0;
    let mut last_event_kind = "start";
    let mut max_gap_ms: u64 = 0;
    let mut max_gap_from = "start";
    let mut max_gap_to = "start";

    let stamp = |kind: &'static str,
                 now: Instant,
                 last_at: &mut Instant,
                 last_kind: &mut &'static str,
                 max_gap: &mut u64,
                 max_from: &mut &'static str,
                 max_to: &mut &'static str| {
        if !opts.latency_trace {
            return;
        }
        let gap = now.duration_since(*last_at).as_millis() as u64;
        if gap > *max_gap {
            *max_gap = gap;
            *max_from = *last_kind;
            *max_to = kind;
        }
        if gap >= LATENCY_GAP_WARN_MS {
            tracing::warn!(
                gap_ms = gap,
                from = %last_kind,
                to = %kind,
                since_start_ms = now.duration_since(stream_t0).as_millis() as u64,
                "LATENCY: stream gap"
            );
        }
        *last_at = now;
        *last_kind = kind;
    };

    let emit_flush = |tokens: &mut TokenAccumulator, force: bool| {
        let flushed = if force {
            tokens.force_flush()
        } else {
            tokens.flush()
        };
        if let Some((text, thinking)) = flushed {
            if !text.is_empty() {
                (callbacks.on_delta)(&message_id, MessageDelta::Text(text));
            }
            if !thinking.is_empty() {
                (callbacks.on_delta)(&message_id, MessageDelta::Thinking(thinking));
            }
        }
    };

    // Throttle mid-stream `on_partial` checkpoints to at most once every 250ms
    // (avoiding O(N²) full-string cloning on every token), while `run_model_phase`
    // always flushes the exact latest partial on cancel / steer / stream error.
    const PARTIAL_CHECKPOINT_INTERVAL: Duration = Duration::from_millis(250);
    let mut last_partial_emit: Option<Instant> = None;

    let mut saw_finish_reason = false;
    tokio::pin!(stream);
    loop {
        let flush_delay = tokens.pending_flush_delay();
        let read_timeout = if saw_finish_reason {
            Some(
                opts.idle_timeout
                    .map_or(TRAILING_USAGE_GRACE, |t| t.min(TRAILING_USAGE_GRACE)),
            )
        } else {
            opts.idle_timeout
        };
        let next = tokio::select! {
            biased;
            _ = async {
                match &opts.lifetime_cancel {
                    Some(token) => token.cancelled().await,
                    None => std::future::pending().await,
                }
            } => anyhow::bail!("aborted"),
            _ = async {
                match &opts.turn_cancel {
                    Some(token) => token.cancelled().await,
                    None => std::future::pending().await,
                }
            } => anyhow::bail!("interrupted by user steer"),
            _ = tokio::time::sleep(flush_delay.unwrap_or(Duration::ZERO)),
                if flush_delay.is_some() => {
                emit_flush(&mut tokens, false);
                continue;
            }
            result = next_event(&mut stream, read_timeout) => result,
        };
        let event = match next {
            Ok(Some(event)) => event?,
            Ok(None) => break,
            Err(_) if saw_finish_reason => {
                // Model already delivered a terminal finish_reason; proxy
                // never sent a trailing usage chunk or [DONE] within grace.
                tracing::debug!("stream ended cleanly after finish_reason grace window");
                break;
            }
            Err(e) => {
                emit_flush(&mut tokens, true);
                return Err(e);
            }
        };
        let now = Instant::now();
        let since = now.duration_since(stream_t0).as_millis() as u64;
        if first_event_ms.is_none() {
            first_event_ms = Some(since);
            tracing::debug!(ttfe_ms = since, "LATENCY: first stream event");
        }

        match event {
            StreamEvent::TextDelta(delta) => {
                if !delta.is_empty() {
                    if first_output_ms.is_none() {
                        first_output_ms = Some(since);
                    }
                    last_output_ms = Some(since);
                    stamp(
                        "text",
                        now,
                        &mut last_event_at,
                        &mut last_event_kind,
                        &mut max_gap_ms,
                        &mut max_gap_from,
                        &mut max_gap_to,
                    );
                    text_delta_count += 1;
                    if first_text_ms.is_none() {
                        first_text_ms = Some(since);
                        tracing::debug!(
                            since_start_ms = since,
                            chars = delta.len(),
                            "LATENCY: first text delta"
                        );
                    }
                    last_text_ms = Some(since);
                }
                tokens.push_text(&delta);
                text_buffer.push_str(&delta);
                partial.text.push_str(&delta);
                if let Some(on_partial) = callbacks.on_partial
                    && last_partial_emit.is_none_or(|t| now.duration_since(t) >= PARTIAL_CHECKPOINT_INTERVAL)
                {
                    on_partial(partial);
                    last_partial_emit = Some(now);
                }
                if tokens.should_flush() {
                    emit_flush(&mut tokens, false);
                }
            }
            StreamEvent::ThinkingDelta(delta) => {
                if !delta.is_empty() {
                    if first_output_ms.is_none() {
                        first_output_ms = Some(since);
                    }
                    last_output_ms = Some(since);
                    stamp(
                        "thinking",
                        now,
                        &mut last_event_at,
                        &mut last_event_kind,
                        &mut max_gap_ms,
                        &mut max_gap_from,
                        &mut max_gap_to,
                    );
                    thinking_delta_count += 1;
                    if first_thinking_ms.is_none() {
                        first_thinking_ms = Some(since);
                        tracing::debug!(
                            since_start_ms = since,
                            chars = delta.len(),
                            "LATENCY: first thinking delta"
                        );
                    }
                    last_thinking_ms = Some(since);
                }
                tokens.push_thinking(&delta);
                thinking_buffer.push_str(&delta);
                partial.thinking.push_str(&delta);
                if let Some(on_partial) = callbacks.on_partial
                    && last_partial_emit.is_none_or(|t| now.duration_since(t) >= PARTIAL_CHECKPOINT_INTERVAL)
                {
                    on_partial(partial);
                    last_partial_emit = Some(now);
                }
                if tokens.should_flush() {
                    emit_flush(&mut tokens, false);
                }
            }
            StreamEvent::ReasoningBlob {
                encrypted_content,
                signature,
                summary,
            } => {
                stamp(
                    "reasoning_blob",
                    now,
                    &mut last_event_at,
                    &mut last_event_kind,
                    &mut max_gap_ms,
                    &mut max_gap_from,
                    &mut max_gap_to,
                );
                if let Some(blob) = encrypted_content {
                    if !blob.is_empty() {
                        reasoning_blob.encrypted_content = Some(blob);
                    }
                }
                if let Some(sig) = signature {
                    if !sig.is_empty() {
                        match &mut reasoning_blob.signature {
                            Some(existing) => existing.push_str(&sig),
                            None => reasoning_blob.signature = Some(sig),
                        }
                    }
                }
                if let Some(s) = summary {
                    if !s.is_empty() {
                        reasoning_blob.summary = Some(s);
                    }
                }
            }
            StreamEvent::ToolCallDelta { .. } => {
                if first_output_ms.is_none() {
                    first_output_ms = Some(since);
                }
                last_output_ms = Some(since);
                stamp(
                    "tool_delta",
                    now,
                    &mut last_event_at,
                    &mut last_event_kind,
                    &mut max_gap_ms,
                    &mut max_gap_from,
                    &mut max_gap_to,
                );
                has_tool_calls = true;
                tool_delta_count += 1;
                last_tool_delta_ms = Some(since);
                if first_tool_ms.is_none() {
                    first_tool_ms = Some(since);
                    let gap_after_thinking = last_thinking_ms
                        .map(|t| since.saturating_sub(t))
                        .unwrap_or(since);
                    let gap_after_text = last_text_ms.map(|t| since.saturating_sub(t)).unwrap_or(0);
                    tracing::info!(
                        since_start_ms = since,
                        gap_after_last_thinking_ms = gap_after_thinking,
                        gap_after_last_text_ms = gap_after_text,
                        "LATENCY: first tool_call delta"
                    );
                }
                if let Some(notify) = accumulator.push(event) {
                    if first_tool_name.is_none() {
                        if let Some(ref name) = notify.name {
                            first_tool_name = Some(name.clone());
                        }
                    }
                    if first_preparing_ms.is_none() {
                        first_preparing_ms = Some(since);
                        tracing::debug!(
                            since_start_ms = since,
                            index = notify.index,
                            name = ?notify.name,
                            call_id = ?notify.call_id,
                            hint_path = ?notify.hint_path,
                            "LATENCY: first tool_preparing emit"
                        );
                    }
                    if let Some(on_prep) = callbacks.on_tool_preparing {
                        on_prep(notify);
                    }
                }
            }
            StreamEvent::FinishReason => {
                stamp(
                    "finish_reason",
                    now,
                    &mut last_event_at,
                    &mut last_event_kind,
                    &mut max_gap_ms,
                    &mut max_gap_from,
                    &mut max_gap_to,
                );
                // Flush buffered text immediately so waiting for the trailing
                // usage chunk adds zero perceived latency for the user.
                emit_flush(&mut tokens, true);
                saw_finish_reason = true;
            }
            StreamEvent::Done => {
                stamp(
                    "done",
                    now,
                    &mut last_event_at,
                    &mut last_event_kind,
                    &mut max_gap_ms,
                    &mut max_gap_from,
                    &mut max_gap_to,
                );
                break;
            }
            StreamEvent::OutputTokens(n) => {
                if n > 0 {
                    provider_output_tokens = Some(n);
                }
            }
            StreamEvent::CacheUsage {
                prompt_cache_hit_tokens,
                prompt_cache_miss_tokens,
            } => {
                merge_cache_usage(
                    &mut cache_usage,
                    prompt_cache_hit_tokens,
                    prompt_cache_miss_tokens,
                );
            }
            StreamEvent::CompleteWithUsage {
                prompt_cache_hit_tokens,
                prompt_cache_miss_tokens,
            } => {
                stamp(
                    "complete_usage",
                    now,
                    &mut last_event_at,
                    &mut last_event_kind,
                    &mut max_gap_ms,
                    &mut max_gap_from,
                    &mut max_gap_to,
                );
                merge_cache_usage(
                    &mut cache_usage,
                    prompt_cache_hit_tokens,
                    prompt_cache_miss_tokens,
                );
                break;
            }
        }
    }

    emit_flush(&mut tokens, true);

    let tool_calls = if has_tool_calls {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            accumulator.into_tool_calls()
        })) {
            Ok(calls) => calls,
            Err(_) => {
                tracing::error!("TURN: tool_calls accumulator panicked");
                anyhow::bail!("tool call accumulator panicked — incomplete SSE stream");
            }
        }
    } else {
        vec![]
    };

    if opts.latency_trace {
        let total_ms = stream_t0.elapsed().as_millis() as u64;
        let thinking_to_tool_ms = match (last_thinking_ms, first_tool_ms) {
            (Some(t), Some(f)) => Some(f.saturating_sub(t)),
            _ => None,
        };
        let text_to_tool_ms = match (last_text_ms, first_tool_ms) {
            (Some(t), Some(f)) => Some(f.saturating_sub(t)),
            _ => None,
        };
        let tool_args_span_ms = match (first_tool_ms, last_tool_delta_ms) {
            (Some(f), Some(l)) => Some(l.saturating_sub(f)),
            _ => None,
        };
        tracing::info!(
            total_ms,
            first_event_ms,
            first_thinking_ms,
            last_thinking_ms,
            first_text_ms,
            last_text_ms,
            first_tool_ms,
            first_preparing_ms,
            last_tool_delta_ms,
            thinking_to_tool_ms,
            text_to_tool_ms,
            tool_args_span_ms,
            max_gap_ms,
            max_gap_from,
            max_gap_to,
            thinking_delta_count,
            text_delta_count,
            tool_delta_count,
            thinking_chars = thinking_buffer.len(),
            text_chars = text_buffer.len(),
            tool_count = tool_calls.len(),
            first_tool_name = ?first_tool_name,
            "LATENCY: collect_stream summary"
        );
    }

    let total_stream_ms = stream_t0.elapsed().as_millis().max(1) as u64;
    let generation_ms = match (first_output_ms, last_output_ms) {
        (Some(first), Some(last)) if last.saturating_sub(first) >= 50 => last.saturating_sub(first),
        _ => total_stream_ms,
    };
    let output_tokens = provider_output_tokens.unwrap_or_else(|| {
        let mut tool_args_chars = 0usize;
        for tc in &tool_calls {
            tool_args_chars += tc.function.name.len() + tc.function.arguments.len();
        }
        estimate_output_tokens(&text_buffer, &thinking_buffer, tool_args_chars)
    });
    let tokens_per_sec = if output_tokens > 0 && generation_ms > 0 {
        ((output_tokens as f64) / (generation_ms as f64 / 1000.0) * 10.0).round() / 10.0
    } else {
        0.0
    };

    Ok(CollectedStream {
        text: text_buffer,
        thinking: thinking_buffer,
        tool_calls,
        message_id,
        cache_usage,
        reasoning_blob,
        output_tokens,
        generation_ms,
        tokens_per_sec,
    })
}

fn estimate_output_tokens(text: &str, thinking: &str, tool_args_bytes: usize) -> u64 {
    let count_str = |s: &str| -> f64 {
        let mut ascii = 0usize;
        let mut non_ascii = 0usize;
        for c in s.chars() {
            if c.is_ascii() {
                ascii += 1;
            } else {
                non_ascii += 1;
            }
        }
        (ascii as f64 / 4.0) + (non_ascii as f64 / 1.5)
    };
    let total = count_str(text) + count_str(thinking) + (tool_args_bytes as f64 / 4.0);
    if total <= 0.0 {
        0
    } else {
        total.ceil() as u64
    }
}

async fn next_event<S>(
    stream: &mut std::pin::Pin<&mut S>,
    idle_timeout: Option<Duration>,
) -> Result<Option<Result<StreamEvent>>>
where
    S: futures::Stream<Item = Result<StreamEvent>>,
{
    match idle_timeout {
        Some(timeout) => match tokio::time::timeout(timeout, stream.next()).await {
            Ok(item) => Ok(item),
            Err(_) => anyhow::bail!("model stream idle timeout after {}s", timeout.as_secs()),
        },
        None => Ok(stream.next().await),
    }
}

fn cancelled(token: Option<&CancellationToken>) -> bool {
    token.is_some_and(CancellationToken::is_cancelled)
}

fn check_cancel(
    lifetime: Option<&CancellationToken>,
    turn: Option<&CancellationToken>,
) -> Result<()> {
    if cancelled(lifetime) {
        anyhow::bail!("aborted");
    }
    if cancelled(turn) {
        anyhow::bail!("interrupted by user steer");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_does_not_gain_interactive_ports() {
        let nested = LoopPolicy::nested();
        assert!(!nested.recovery);
        assert!(!nested.ask_user);
        assert!(!nested.steering);
        assert_eq!(nested.compact, CompactMode::TrimToFit);
        assert_eq!(nested.tool_mode, ToolExecutionMode::Parallel);
        assert_eq!(nested.max_stream_attempts(), 3);
        assert!(nested.stream_idle_timeout().is_some());
        assert_eq!(nested.stream_idle_timeout(), Some(Duration::from_secs(90)));
        assert!(!nested.reject_empty_response());
    }

    #[test]
    fn interactive_keeps_steer_and_ask_user() {
        let interactive = LoopPolicy::interactive();
        assert!(interactive.recovery);
        assert!(interactive.ask_user);
        assert!(interactive.steering);
        assert_eq!(interactive.compact, CompactMode::DualTranscript);
        assert_eq!(interactive.max_stream_attempts(), 4);
        assert!(interactive.stream_idle_timeout().is_some());
        assert!(interactive.reject_empty_response());
    }

    #[test]
    fn stream_partial_keeps_longest_attempt() {
        let mut acc = StreamPartial {
            text: "ab".into(),
            thinking: "t".into(),
            message_id: Some("1".into()),
        };
        acc.merge_attempt(&StreamPartial {
            text: "abcd".into(),
            thinking: String::new(),
            message_id: None,
        });
        assert_eq!(acc.text, "abcd");
        assert_eq!(acc.thinking, "t");
        assert_eq!(acc.message_id.as_deref(), Some("1"));
    }

    #[test]
    fn promote_thinking_fills_empty_text() {
        let mut text = String::new();
        let mut thinking = " the answer ".into();
        assert!(promote_thinking_to_text(&mut text, &mut thinking));
        assert_eq!(text, "the answer");
        assert!(thinking.is_empty());
    }

    #[test]
    fn promote_thinking_leaves_existing_text() {
        let mut text = "keep".into();
        let mut thinking = "hidden".into();
        assert!(!promote_thinking_to_text(&mut text, &mut thinking));
        assert_eq!(text, "keep");
        assert_eq!(thinking, "hidden");
    }

    #[tokio::test]
    async fn collect_model_stream_concatenates_text_and_emits_deltas() {
        let events = vec![
            Ok(StreamEvent::TextDelta("hel".into())),
            Ok(StreamEvent::TextDelta("lo".into())),
            Ok(StreamEvent::Done),
        ];
        let stream = futures::stream::iter(events);
        let mut partial = StreamPartial::default();
        let deltas = std::sync::Mutex::new(Vec::new());
        let on_delta = |_: &str, delta: MessageDelta| deltas.lock().unwrap().push(delta);
        let callbacks = StreamCallbacks {
            on_delta: &on_delta,
            on_tool_preparing: None,
            on_partial: None,
        };
        let collected = collect_model_stream(
            stream,
            &mut partial,
            StreamCollectOptions {
                lifetime_cancel: None,
                turn_cancel: None,
                idle_timeout: None,
                latency_trace: false,
            },
            &callbacks,
        )
        .await
        .unwrap();
        assert_eq!(collected.text, "hello");
        assert!(collected.tool_calls.is_empty());
        assert_eq!(partial.text, "hello");
        let deltas = deltas.lock().unwrap();
        let joined: String = deltas
            .iter()
            .filter_map(|d| match d {
                MessageDelta::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(joined, "hello");
        assert!(collected.output_tokens >= 1);
        assert!(collected.generation_ms >= 1);
        assert!(collected.tokens_per_sec > 0.0);
    }

    #[tokio::test]
    async fn collect_model_stream_prefers_provider_output_tokens() {
        let events = vec![
            Ok(StreamEvent::TextDelta("short".into())),
            Ok(StreamEvent::OutputTokens(128)),
            Ok(StreamEvent::Done),
        ];
        let stream = futures::stream::iter(events);
        let mut partial = StreamPartial::default();
        let on_delta = |_: &str, _: MessageDelta| {};
        let callbacks = StreamCallbacks {
            on_delta: &on_delta,
            on_tool_preparing: None,
            on_partial: None,
        };
        let collected = collect_model_stream(
            stream,
            &mut partial,
            StreamCollectOptions {
                lifetime_cancel: None,
                turn_cancel: None,
                idle_timeout: None,
                latency_trace: false,
            },
            &callbacks,
        )
        .await
        .unwrap();
        assert_eq!(collected.output_tokens, 128);
        assert!(collected.tokens_per_sec > 0.0);
    }

    #[test]
    fn estimate_output_tokens_handles_ascii_and_cjk() {
        assert_eq!(estimate_output_tokens("", "", 0), 0);
        assert_eq!(estimate_output_tokens("12345678", "", 0), 2);
        assert_eq!(estimate_output_tokens("你好世界测试", "", 0), 4);
    }

    #[tokio::test]
    async fn collect_model_stream_keeps_tool_calls() {
        let events = vec![
            Ok(StreamEvent::ToolCallDelta {
                index: 0,
                id: Some("call_1".into()),
                function_name: Some("read_file".into()),
                arguments_delta: Some(r#"{"path":"a.rs"}"#.into()),
            }),
            Ok(StreamEvent::Done),
        ];
        let stream = futures::stream::iter(events);
        let mut partial = StreamPartial::default();
        let on_delta = |_: &str, _: MessageDelta| {};
        let preparing = std::sync::atomic::AtomicUsize::new(0);
        let on_prep = |_: ToolPreparingNotify| {
            preparing.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        };
        let callbacks = StreamCallbacks {
            on_delta: &on_delta,
            on_tool_preparing: Some(&on_prep),
            on_partial: None,
        };
        let collected = collect_model_stream(
            stream,
            &mut partial,
            StreamCollectOptions {
                lifetime_cancel: None,
                turn_cancel: None,
                idle_timeout: None,
                latency_trace: false,
            },
            &callbacks,
        )
        .await
        .unwrap();
        assert_eq!(collected.tool_calls.len(), 1);
        assert_eq!(collected.tool_calls[0].id, "call_1");
        assert_eq!(collected.tool_calls[0].function.name, "read_file");
        assert_eq!(
            collected.tool_calls[0].function.arguments,
            r#"{"path":"a.rs"}"#
        );
        assert!(preparing.load(std::sync::atomic::Ordering::Relaxed) >= 1);
    }

    #[tokio::test]
    async fn collect_model_stream_stops_on_turn_cancel() {
        let token = tokio_util::sync::CancellationToken::new();
        let stream = futures::stream::pending::<Result<StreamEvent>>();
        let mut partial = StreamPartial::default();
        let on_delta = |_: &str, _: MessageDelta| {};
        let callbacks = StreamCallbacks {
            on_delta: &on_delta,
            on_tool_preparing: None,
            on_partial: None,
        };
        let cancel = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            cancel.cancel();
        });
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            collect_model_stream(
                stream,
                &mut partial,
                StreamCollectOptions {
                    lifetime_cancel: None,
                    turn_cancel: Some(token.clone()),
                    idle_timeout: Some(Duration::from_secs(90)),
                    latency_trace: false,
                },
                &callbacks,
            ),
        )
        .await;
        let err = result
            .expect("cancel must not wait for the idle timeout")
            .expect_err("cancelled stream must error");
        assert!(
            err.to_string().contains("interrupted"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn collect_model_stream_captures_trailing_openrouter_usage_chunk() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let sse_wire = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10000,\"completion_tokens\":42,\"prompt_tokens_details\":{\"cached_tokens\":8000}}}\n\n",
            "data: [DONE]\n\n"
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse_wire.len(),
                    sse_wire
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let resp = reqwest::Client::new()
            .get(format!("http://{addr}/sse"))
            .send()
            .await
            .unwrap();
        let stream = crate::client::streaming::SseParser::parse_stream(resp);
        let mut partial = StreamPartial::default();
        let on_delta = |_: &str, _: MessageDelta| {};
        let callbacks = StreamCallbacks {
            on_delta: &on_delta,
            on_tool_preparing: None,
            on_partial: None,
        };
        let collected = collect_model_stream(
            stream,
            &mut partial,
            StreamCollectOptions {
                lifetime_cancel: None,
                turn_cancel: None,
                idle_timeout: Some(Duration::from_secs(5)),
                latency_trace: false,
            },
            &callbacks,
        )
        .await
        .unwrap();

        assert_eq!(collected.text, "ok");
        assert_eq!(collected.cache_usage.hit_tokens, 8000);
        assert_eq!(collected.cache_usage.miss_tokens, 2000);
        assert!((collected.cache_usage.hit_rate() - 0.8).abs() < 1e-6);
    }

    #[tokio::test]
    async fn collect_model_stream_preserves_anthropic_usage_and_ignores_empty_filter_chunks() {
        let events = vec![
            // Leading empty-choices filter chunk (becomes empty TextDelta)
            Ok(StreamEvent::TextDelta(String::new())),
            // Anthropic message_start carries full prompt cache breakdown
            Ok(StreamEvent::CacheUsage {
                prompt_cache_hit_tokens: Some(7000),
                prompt_cache_miss_tokens: Some(3000),
            }),
            Ok(StreamEvent::TextDelta("done".into())),
            // Subsequent message_delta with zero input tokens must not clobber hit/miss
            Ok(StreamEvent::CacheUsage {
                prompt_cache_hit_tokens: Some(0),
                prompt_cache_miss_tokens: Some(0),
            }),
            Ok(StreamEvent::FinishReason),
            Ok(StreamEvent::Done),
        ];
        let mut partial = StreamPartial::default();
        let on_delta = |_: &str, _: MessageDelta| {};
        let callbacks = StreamCallbacks {
            on_delta: &on_delta,
            on_tool_preparing: None,
            on_partial: None,
        };
        let collected = collect_model_stream(
            futures::stream::iter(events),
            &mut partial,
            StreamCollectOptions {
                lifetime_cancel: None,
                turn_cancel: None,
                idle_timeout: Some(Duration::from_secs(5)),
                latency_trace: false,
            },
            &callbacks,
        )
        .await
        .unwrap();
        assert_eq!(collected.text, "done");
        assert_eq!(collected.cache_usage.hit_tokens, 7000);
        assert_eq!(collected.cache_usage.miss_tokens, 3000);
    }

    #[tokio::test]
    async fn collect_model_stream_finishes_cleanly_if_proxy_stalls_after_finish_reason() {
        let stream = futures::stream::iter(vec![
            Ok(StreamEvent::TextDelta("reply".into())),
            Ok(StreamEvent::FinishReason),
        ])
        .chain(futures::stream::pending());
        let mut partial = StreamPartial::default();
        let on_delta = |_: &str, _: MessageDelta| {};
        let callbacks = StreamCallbacks {
            on_delta: &on_delta,
            on_tool_preparing: None,
            on_partial: None,
        };
        let collected = collect_model_stream(
            stream,
            &mut partial,
            StreamCollectOptions {
                lifetime_cancel: None,
                turn_cancel: None,
                idle_timeout: Some(Duration::from_millis(80)),
                latency_trace: false,
            },
            &callbacks,
        )
        .await
        .unwrap();
        assert_eq!(collected.text, "reply");
        assert_eq!(collected.cache_usage.total(), 0);
    }

    #[test]
    fn nested_apply_compact_drops_old_groups_in_long_single_turn_subagent() {
        use crate::types::{FunctionCall, ToolCall};

        let mut ctx = Context::new("subagent system", 6_000);
        ctx.add(Message::user("audit whole repo"));
        for i in 0..10 {
            let id = format!("call_{i}");
            ctx.add(Message::assistant_with_tools(
                &format!("<think>thinking step {i}</think>\nstep {i}"),
                vec![ToolCall {
                    id: id.clone(),
                    call_type: "function".into(),
                    function: FunctionCall {
                        name: "read_file".into(),
                        arguments: format!(r#"{{"path":"src/file_{i}.rs"}}"#),
                    },
                }],
            ));
            ctx.add(Message::tool(
                id,
                format!(
                    "fn mod_{i}() {{ /* {} */ }}",
                    format!("step_{i}_body ").repeat(450)
                ),
                Some("read_file".into()),
            ));
        }

        let usable = crate::context::usable_input_budget(6_000, Some(1_000));
        let threshold = (usable as f64 * ctx.compressor.auto_compact_threshold) as usize;
        assert!(
            ctx.current_token_count() > threshold,
            "fixture must exceed nested threshold before compact"
        );

        apply_compact_with_output_budget(LoopPolicy::nested(), &mut ctx, Some(1_000));
        assert!(
            ctx.current_token_count() < threshold,
            "nested subagent compact must shrink single-turn ReAct below threshold (got {} >= {})",
            ctx.current_token_count(),
            threshold
        );
        assert!(crate::compressor::is_valid_message_topology(
            ctx.raw_messages()
        ));
    }

    #[test]
    fn join_continuation_merges_utf8_cjk_and_deduplicates_overlap() {
        assert_eq!(
            join_continuation("Hello world", "world, welcome!"),
            "Hello world, welcome!"
        );
        assert_eq!(
            join_continuation("Hello", "Hello, world!"),
            "Hello, world!"
        );
        assert_eq!(
            join_continuation("第一部分内容结束", "内容结束，继续第二部分"),
            "第一部分内容结束，继续第二部分"
        );
        assert_eq!(join_continuation("part1 ", "part2"), "part1 part2");
    }

    #[tokio::test]
    async fn run_model_phase_fails_fast_on_401_and_context_overflow_without_retries() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        for (status, body, expect_overflow) in [
            (401u16, r#"{"error":"invalid api key"}"#, false),
            (
                400u16,
                r#"{"error":"maximum context length exceeded"}"#,
                true,
            ),
        ] {
            let hits = Arc::new(AtomicUsize::new(0));
            let h = hits.clone();
            let resp_body = body.to_string();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else {
                        break;
                    };
                    h.fetch_add(1, Ordering::SeqCst);
                    let rb = resp_body.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let _ = sock.read(&mut buf).await;
                        let resp = format!(
                            "HTTP/1.1 {status} Err\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{rb}",
                            rb.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    });
                }
            });

            let mut cfg = crate::config::ModelConfig::default();
            cfg.base_url = format!("http://{addr}/v1");
            cfg.api_key = "k".into();
            cfg.model_id = format!("test-fastfail-{status}");
            cfg.api_mode = Some(crate::config::ApiMode::ChatCompletions);
            let client = OpenAIClient::new(cfg);

            let retries = AtomicUsize::new(0);
            let on_delta = |_: &str, _: MessageDelta| {};
            let on_retry = |_: u32, _: u64, _: &str| {
                retries.fetch_add(1, Ordering::SeqCst);
            };
            let t0 = Instant::now();
            let err = run_model_phase(ModelCall {
                client: &client,
                policy: LoopPolicy::interactive(),
                messages: vec![Message::user("hi")],
                tools: &[],
                cache_hint: None,
                required_tool: None,
                lifetime_cancel: None,
                turn_cancel: None,
                callbacks: StreamCallbacks {
                    on_delta: &on_delta,
                    on_tool_preparing: None,
                    on_partial: None,
                },
                on_retry: Some(&on_retry),
                on_stream_open: None,
            })
            .await
            .expect_err("4xx must fail");

            assert!(
                t0.elapsed() < Duration::from_secs(1),
                "4xx must fail fast without backoff sleep, took {:?}",
                t0.elapsed()
            );
            assert_eq!(hits.load(Ordering::SeqCst), 1, "4xx must hit server once");
            assert_eq!(retries.load(Ordering::SeqCst), 0, "4xx must emit 0 retries");
            let model_err = err
                .downcast_ref::<ModelCallError>()
                .expect("typed ModelCallError");
            assert!(!model_err.is_retryable());
            assert_eq!(model_err.is_context_overflow(), expect_overflow);
            server.abort();
        }
    }

    #[tokio::test]
    async fn run_model_phase_uses_single_retry_budget_and_reports_real_reason() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                h.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = sock.read(&mut buf).await;
                    let body = r#"{"error":"bad gateway"}"#;
                    let resp = format!(
                        "HTTP/1.1 502 Bad Gateway\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let mut cfg = crate::config::ModelConfig::default();
        cfg.base_url = format!("http://{addr}/v1");
        cfg.api_key = "k".into();
        cfg.model_id = "test-502-budget".into();
        cfg.api_mode = Some(crate::config::ApiMode::ChatCompletions);
        let client = OpenAIClient::new(cfg);

        let reasons = std::sync::Mutex::new(Vec::<String>::new());
        let on_delta = |_: &str, _: MessageDelta| {};
        let on_retry = |_: u32, _: u64, reason: &str| {
            reasons.lock().unwrap().push(reason.to_string());
        };
        // Use nested policy (3 attempts, fast 300ms base) so test finishes in <1.5s.
        let err = run_model_phase(ModelCall {
            client: &client,
            policy: LoopPolicy::nested(),
            messages: vec![Message::user("hi")],
            tools: &[],
            cache_hint: None,
            required_tool: None,
            lifetime_cancel: None,
            turn_cancel: None,
            callbacks: StreamCallbacks {
                on_delta: &on_delta,
                on_tool_preparing: None,
                on_partial: None,
            },
            on_retry: Some(&on_retry),
            on_stream_open: None,
        })
        .await
        .expect_err("persistent 502 must fail after budget");

        // Exactly 3 HTTP hits (no 3x3=9 multiplication!).
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        let recorded = reasons.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert!(recorded.iter().all(|r| r == "server error 502"));
        assert!(matches!(
            err.downcast_ref::<ModelCallError>(),
            Some(ModelCallError::ServerError { status: 502 })
        ));
        server.abort();
    }

    #[tokio::test]
    async fn run_model_phase_preserves_partial_prefix_across_mid_stream_drop() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let n = h.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut buf = [0u8; 8192];
                    let _ = sock.read(&mut buf).await;
                    if n == 0 {
                        // Chunked SSE stream that sends first half, then drops TCP
                        // mid-chunk (no terminating 0\r\n\r\n) so reqwest errors!
                        let chunk1 = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Alpha beta\"},\"finish_reason\":null}]}\n\n";
                        let wire = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n",
                            chunk1.len(),
                            chunk1
                        );
                        let _ = sock.write_all(wire.as_bytes()).await;
                        let _ = sock.flush().await;
                        drop(sock);
                    } else {
                        let sse = concat!(
                            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"beta gamma\"},\"finish_reason\":\"stop\"}]}\n\n",
                            "data: [DONE]\n\n"
                        );
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            sse.len(),
                            sse
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    }
                });
            }
        });

        let mut cfg = crate::config::ModelConfig::default();
        cfg.base_url = format!("http://{addr}/v1");
        cfg.api_key = "k".into();
        cfg.model_id = "test-midstream-merge".into();
        cfg.api_mode = Some(crate::config::ApiMode::ChatCompletions);
        let client = OpenAIClient::new(cfg);

        let on_delta = |_: &str, _: MessageDelta| {};
        let collected = run_model_phase(ModelCall {
            client: &client,
            policy: LoopPolicy::nested(),
            messages: vec![Message::user("continue test")],
            tools: &[],
            cache_hint: None,
            required_tool: None,
            lifetime_cancel: None,
            turn_cancel: None,
            callbacks: StreamCallbacks {
                on_delta: &on_delta,
                on_tool_preparing: None,
                on_partial: None,
            },
            on_retry: None,
            on_stream_open: None,
        })
        .await
        .expect("second attempt should succeed");

        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert_eq!(
            collected.text, "Alpha beta gamma",
            "continuation must preserve first-half checkpoint and deduplicate overlap"
        );
        server.abort();
    }
}
