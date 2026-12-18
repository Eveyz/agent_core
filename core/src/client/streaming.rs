use crate::types::StreamEvent;
use anyhow::Result;
use futures::stream::{self, Stream};
use reqwest::Response;
use serde_json::Value;
use std::collections::VecDeque;
use tracing::debug;

fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    &s[..crate::util::floor_char_boundary(s, max_bytes)]
}

pub struct SseParser;

impl SseParser {
    pub fn parse_stream(response: Response) -> impl Stream<Item = Result<StreamEvent>> {
        stream::unfold(
            (response, String::new(), 0usize, false, VecDeque::new()),
            |(mut resp, mut buffer, mut cursor, mut done, mut pending)| async move {
                if let Some(event) = pending.pop_front() {
                    return Some((Ok(event), (resp, buffer, cursor, done, pending)));
                }
                if done {
                    return None;
                }

                loop {
                    if let Some(rel_end) = buffer[cursor..].find('\n') {
                        let line_end = cursor + rel_end;
                        let line = buffer[cursor..line_end].trim();
                        cursor = line_end + 1;

                        if line.is_empty() {
                            continue;
                        }

                        if let Some(raw_data) = line.strip_prefix("data:") {
                            let data = raw_data.trim_start();
                            if data == "[DONE]" {
                                done = true;
                                return Some((
                                    Ok(StreamEvent::Done),
                                    (resp, buffer, cursor, done, pending),
                                ));
                            }

                            if data.len() < 300 {
                                debug!(%data, "SSE data");
                            } else {
                                debug!(
                                    len = data.len(),
                                    prefix = %truncate_utf8_prefix(data, 200),
                                    "SSE data (truncated)"
                                );
                            }

                            match parse_sse_data(data) {
                                Ok(events) => {
                                    pending.extend(events);
                                    if let Some(event) = pending.pop_front() {
                                        return Some((
                                            Ok(event),
                                            (resp, buffer, cursor, done, pending),
                                        ));
                                    }
                                }
                                Err(e) => {
                                    debug!(error = %e, %data, "SSE parse error");
                                    continue;
                                }
                            }
                        }
                        continue;
                    }

                    // Compact consumed prefix once per network chunk instead of
                    // reallocating the remaining buffer on every SSE line (O(K²) -> O(K)).
                    if cursor > 0 {
                        if cursor >= buffer.len() {
                            buffer.clear();
                        } else {
                            buffer.drain(..cursor);
                        }
                        cursor = 0;
                    }

                    match resp.chunk().await {
                        Ok(Some(chunk)) => {
                            let text = String::from_utf8_lossy(&chunk);
                            if text.len() < 300 {
                                debug!(chunk = %text, "SSE raw chunk");
                            } else {
                                debug!(
                                    len = text.len(),
                                    prefix = %truncate_utf8_prefix(&text, 200),
                                    "SSE raw chunk (truncated)"
                                );
                            }
                            buffer.push_str(&text);
                        }
                        Ok(None) => {
                            let remaining = &buffer[cursor..];
                            if !remaining.trim().is_empty() {
                                let trimmed = remaining.trim();
                                if trimmed.starts_with('{') {
                                    debug!(body = %trimmed, "SSE stream ended with non-SSE JSON (likely an API error)");
                                    done = true;
                                    return Some((
                                        Err(anyhow::anyhow!(
                                            "API returned non-SSE response: {}",
                                            if trimmed.len() > 300 {
                                                truncate_utf8_prefix(trimmed, 300)
                                            } else {
                                                trimmed
                                            }
                                        )),
                                        (resp, buffer, cursor, done, pending),
                                    ));
                                }
                                debug!(remaining = %trimmed, "SSE stream ended with unparsed data");
                            }
                            done = true;
                            return Some((
                                Ok(StreamEvent::Done),
                                (resp, buffer, cursor, done, pending),
                            ));
                        }
                        Err(e) => {
                            done = true;
                            return Some((
                                Err(anyhow::anyhow!("stream error: {e}")),
                                (resp, buffer, cursor, done, pending),
                            ));
                        }
                    }
                }
            },
        )
    }
}

fn parse_sse_data(data: &str) -> Result<Vec<StreamEvent>> {
    let v: Value = serde_json::from_str(data)?;

    // ── OpenAI Responses API events ────────────────────────────────
    if let Some(event_type) = v["type"].as_str() {
        match event_type {
            "response.reasoning_summary_text.delta" => {
                if let Some(delta) = v["delta"].as_str() {
                    return Ok(vec![StreamEvent::ThinkingDelta(delta.to_string())]);
                }
            }
            "response.output_text.delta" => {
                if let Some(delta) = v["delta"].as_str() {
                    return Ok(vec![StreamEvent::TextDelta(delta.to_string())]);
                }
            }
            "response.output_item.added" => {
                let item = &v["item"];
                if item["type"].as_str() == Some("function_call") {
                    let index = v["output_index"].as_u64().unwrap_or(0) as usize;
                    return Ok(vec![StreamEvent::ToolCallDelta {
                        index,
                        id: item["call_id"]
                            .as_str()
                            .or_else(|| item["id"].as_str())
                            .map(|s| s.to_string()),
                        function_name: item["name"].as_str().map(|s| s.to_string()),
                        arguments_delta: None,
                    }]);
                }
            }
            "response.output_item.done" => {
                let item = &v["item"];
                if item["type"].as_str() == Some("reasoning") {
                    return Ok(vec![StreamEvent::ReasoningBlob {
                        encrypted_content: item["encrypted_content"]
                            .as_str()
                            .map(|s| s.to_string()),
                        signature: None,
                        summary: item["summary"]
                            .as_array()
                            .and_then(|a| a.first())
                            .and_then(|s| s["text"].as_str())
                            .map(|s| s.to_string()),
                    }]);
                }
                if item["type"].as_str() == Some("function_call") {
                    let index = v["output_index"].as_u64().unwrap_or(0) as usize;
                    return Ok(vec![StreamEvent::ToolCallDelta {
                        index,
                        id: item["call_id"]
                            .as_str()
                            .or_else(|| item["id"].as_str())
                            .map(|s| s.to_string()),
                        function_name: item["name"].as_str().map(|s| s.to_string()),
                        arguments_delta: item["arguments"].as_str().map(|s| s.to_string()),
                    }]);
                }
            }
            "response.completed" | "response.done" => {
                let mut out = Vec::new();
                if let Some(output_tokens) = output_usage_tokens(&v) {
                    out.push(StreamEvent::OutputTokens(output_tokens));
                }
                out.push(cache_usage_event(&v).unwrap_or(StreamEvent::Done));
                return Ok(out);
            }
            _ => {}
        }
    }

    // ── Anthropic Messages SSE ─────────────────────────────────────
    if let Some(delta_type) = v["delta"]["type"].as_str() {
        match delta_type {
            "thinking_delta" => {
                if let Some(t) = v["delta"]["thinking"].as_str() {
                    return Ok(vec![StreamEvent::ThinkingDelta(t.to_string())]);
                }
            }
            "signature_delta" => {
                if let Some(sig) = v["delta"]["signature"].as_str() {
                    return Ok(vec![StreamEvent::ReasoningBlob {
                        encrypted_content: None,
                        signature: Some(sig.to_string()),
                        summary: None,
                    }]);
                }
            }
            "text_delta" => {
                if let Some(t) = v["delta"]["text"].as_str() {
                    return Ok(vec![StreamEvent::TextDelta(t.to_string())]);
                }
            }
            "input_json_delta" => {
                if let Some(partial) = v["delta"]["partial_json"].as_str() {
                    return Ok(vec![StreamEvent::ToolCallDelta {
                        index: v["index"].as_u64().unwrap_or(0) as usize,
                        id: None,
                        function_name: None,
                        arguments_delta: Some(partial.to_string()),
                    }]);
                }
            }
            _ => {}
        }
    }
    if v["type"].as_str() == Some("content_block_start") {
        let block = &v["content_block"];
        if block["type"].as_str() == Some("tool_use") {
            return Ok(vec![StreamEvent::ToolCallDelta {
                index: v["index"].as_u64().unwrap_or(0) as usize,
                id: block["id"].as_str().map(|s| s.to_string()),
                function_name: block["name"].as_str().map(|s| s.to_string()),
                arguments_delta: Some(String::new()),
            }]);
        }
        if block["type"].as_str() == Some("thinking") {
            // thinking block start — signature may arrive later via signature_delta
            return Ok(vec![StreamEvent::TextDelta(String::new())]);
        }
    }
    if v["type"].as_str() == Some("message_start") {
        return Ok(vec![
            cache_usage_snapshot_event(&v).unwrap_or_else(|| StreamEvent::TextDelta(String::new())),
        ]);
    }
    if v["type"].as_str() == Some("message_delta") {
        let mut out = Vec::new();
        if let Some(output_tokens) = output_usage_tokens(&v) {
            out.push(StreamEvent::OutputTokens(output_tokens));
        }
        if let Some(usage_event) = cache_usage_snapshot_event(&v) {
            out.push(usage_event);
        }
        out.push(StreamEvent::FinishReason);
        return Ok(out);
    }
    if v["type"].as_str() == Some("message_stop") {
        return Ok(vec![StreamEvent::Done]);
    }

    // ── Chat Completions (OpenAI-compat / DeepSeek) ────────────────
    let choices = match v["choices"].as_array() {
        Some(c) => c,
        None => {
            // Unknown shape — ignore quietly rather than fail the stream.
            return Ok(vec![StreamEvent::TextDelta(String::new())]);
        }
    };

    if choices.is_empty() {
        // Providers like OpenAI/OpenRouter send a trailing usage-only chunk
        // with `choices: []` right after `finish_reason` and before `[DONE]`.
        // Gateways like Azure also emit leading prompt-filter chunks with
        // `choices: []` and no `usage` — those must be ignored, not treated as Done.
        let mut out = Vec::new();
        if let Some(output_tokens) = output_usage_tokens(&v) {
            out.push(StreamEvent::OutputTokens(output_tokens));
        }
        if let Some(usage_ev) = cache_usage_event(&v) {
            out.push(usage_ev);
        } else if out.is_empty() {
            out.push(StreamEvent::TextDelta(String::new()));
        }
        return Ok(out);
    }

    let choice = &choices[0];
    let delta = &choice["delta"];

    let mut events = Vec::new();

    // Providers may combine their final delta, finish_reason, and usage in a
    // single SSE object. Collect every meaningful event from that object.
    if let Some(tool_calls) = delta["tool_calls"].as_array() {
        for (pos, tc) in tool_calls.iter().enumerate() {
            let index = tc["index"].as_u64().map(|i| i as usize).unwrap_or(pos);
            events.push(StreamEvent::ToolCallDelta {
                index,
                id: tc["id"].as_str().map(|s| s.to_string()),
                function_name: tc["function"]["name"].as_str().map(|s| s.to_string()),
                arguments_delta: tc["function"]["arguments"].as_str().map(|s| s.to_string()),
            });
        }
    }

    if let Some(thinking) = delta["reasoning_content"].as_str()
        && !thinking.is_empty()
    {
        events.push(StreamEvent::ThinkingDelta(thinking.to_string()));
    }

    if let Some(content) = delta["content"].as_str()
        && !content.is_empty()
    {
        events.push(StreamEvent::TextDelta(content.to_string()));
    }

    if let Some(finish_reason) = choice["finish_reason"].as_str()
        && (finish_reason == "stop" || finish_reason == "tool_calls")
    {
        if let Some(output_tokens) = output_usage_tokens(&v) {
            events.push(StreamEvent::OutputTokens(output_tokens));
        }
        // If usage is bundled in the same chunk (e.g. DeepSeek), complete immediately.
        // Otherwise emit `FinishReason` so the loop drains the trailing usage chunk
        // (`choices: []`, `usage: {...}`) sent before `[DONE]` by OpenAI/OpenRouter/vLLM.
        events.push(cache_usage_event(&v).unwrap_or(StreamEvent::FinishReason));
    }

    if events.is_empty() {
        events.push(StreamEvent::TextDelta(String::new()));
    }
    Ok(events)
}

/// Normalize cache usage across DeepSeek/OpenAI-compatible, OpenAI Responses,
/// and Anthropic response shapes.
fn cache_usage_tokens(v: &Value) -> Option<(u64, u64)> {
    let usage = v
        .get("usage")
        .filter(|u| u.is_object())
        .or_else(|| {
            v.get("response")
                .and_then(|response| response.get("usage"))
                .filter(|u| u.is_object())
        })
        .or_else(|| {
            v.get("message")
                .and_then(|message| message.get("usage"))
                .filter(|u| u.is_object())
        })?;

    let deepseek_hit = usage["prompt_cache_hit_tokens"].as_u64();
    let deepseek_miss = usage["prompt_cache_miss_tokens"].as_u64();
    if deepseek_hit.is_some() || deepseek_miss.is_some() {
        return Some((deepseek_hit.unwrap_or(0), deepseek_miss.unwrap_or(0)));
    }

    let anthropic_hit = usage["cache_read_input_tokens"].as_u64();
    let anthropic_created = usage["cache_creation_input_tokens"].as_u64();
    if anthropic_hit.is_some() || anthropic_created.is_some() {
        let miss = usage["input_tokens"].as_u64().unwrap_or(0) + anthropic_created.unwrap_or(0);
        return Some((anthropic_hit.unwrap_or(0), miss));
    }

    let total = usage["prompt_tokens"]
        .as_u64()
        .or_else(|| usage["input_tokens"].as_u64());
    let cached = usage["prompt_tokens_details"]["cached_tokens"]
        .as_u64()
        .or_else(|| usage["input_tokens_details"]["cached_tokens"].as_u64());
    if total.is_some() || cached.is_some() {
        let hit = cached.unwrap_or(0);
        return Some((hit, total.unwrap_or(hit).saturating_sub(hit)));
    }

    None
}

fn output_usage_tokens(v: &Value) -> Option<u64> {
    let usage = v
        .get("usage")
        .filter(|u| u.is_object())
        .or_else(|| {
            v.get("response")
                .and_then(|response| response.get("usage"))
                .filter(|u| u.is_object())
        })
        .or_else(|| {
            v.get("message")
                .and_then(|message| message.get("usage"))
                .filter(|u| u.is_object())
        })?;
    usage["completion_tokens"]
        .as_u64()
        .or_else(|| usage["output_tokens"].as_u64())
        .filter(|&n| n > 0)
}

fn cache_usage_event(v: &Value) -> Option<StreamEvent> {
    cache_usage_tokens(v).map(|(hit, miss)| StreamEvent::CompleteWithUsage {
        prompt_cache_hit_tokens: Some(hit),
        prompt_cache_miss_tokens: Some(miss),
    })
}

fn cache_usage_snapshot_event(v: &Value) -> Option<StreamEvent> {
    cache_usage_tokens(v).map(|(hit, miss)| StreamEvent::CacheUsage {
        prompt_cache_hit_tokens: Some(hit),
        prompt_cache_miss_tokens: Some(miss),
    })
}

pub struct ToolCallAccumulator {
    calls: std::collections::HashMap<usize, PartialToolCall>,
}

#[derive(Default)]
struct PartialToolCall {
    id: Option<String>,
    function_name: Option<String>,
    arguments: String,
    /// Last path hint we already notified the UI about (dedupe + skip future rescans).
    notified_hint_path: Option<String>,
    /// Byte offset in `arguments` up to which we have already scanned for a path
    /// key — prevents O(N²) full-string rescans on 50 KB+ `write_file`/`edit` streams.
    hint_scan_from: usize,
    /// Whether we have emitted at least one preparing notification for this slot.
    notified_once: bool,
}

/// Snapshot of a partial tool call worth surfacing to the UI mid-stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolPreparingNotify {
    pub index: usize,
    pub call_id: Option<String>,
    pub name: Option<String>,
    pub hint_path: Option<String>,
}

impl Default for ToolCallAccumulator {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolCallAccumulator {
    pub fn new() -> Self {
        Self {
            calls: std::collections::HashMap::new(),
        }
    }

    /// Push a tool-call delta. Returns a notify snapshot when name, call_id, or
    /// hint_path first becomes available / changes — so callers can emit
    /// `tool_preparing` without flooding on every args fragment.
    pub fn push(&mut self, event: StreamEvent) -> Option<ToolPreparingNotify> {
        let StreamEvent::ToolCallDelta {
            index,
            id,
            function_name,
            arguments_delta,
        } = event
        else {
            return None;
        };

        let entry = self.calls.entry(index).or_default();
        let mut changed = !entry.notified_once;

        if let Some(id) = id
            && entry.id.as_ref() != Some(&id)
        {
            entry.id = Some(id);
            changed = true;
        }
        if let Some(name) = function_name
            && entry.function_name.as_ref() != Some(&name)
        {
            entry.function_name = Some(name);
            changed = true;
        }
        if let Some(delta) = arguments_delta {
            entry.arguments.push_str(&delta);
        }

        // Only scan for a path hint until the first complete path hint is found,
        // and advance `hint_scan_from` incrementally so streaming a 50 KB payload
        // is O(N) instead of O(N²).
        if entry.notified_hint_path.is_none() && !entry.arguments.is_empty() {
            let scan_slice = &entry.arguments[entry.hint_scan_from..];
            match scan_path_hint_incremental(scan_slice) {
                PathHintScan::Found(hint) => {
                    entry.notified_hint_path = Some(hint);
                    changed = true;
                }
                PathHintScan::PendingAt(rel_pos) => {
                    // Hold cursor right at the incomplete `"path": "...` key.
                    entry.hint_scan_from += rel_pos;
                }
                PathHintScan::NotFound => {
                    // Keep 16 bytes of overlap in case `"file_path"` spans a delta boundary.
                    let next = entry.arguments.len().saturating_sub(16);
                    entry.hint_scan_from = crate::util::floor_char_boundary(&entry.arguments, next);
                }
            }
        }

        if !changed {
            return None;
        }

        entry.notified_once = true;
        Some(ToolPreparingNotify {
            index,
            call_id: entry.id.clone(),
            name: entry.function_name.clone(),
            hint_path: entry.notified_hint_path.clone(),
        })
    }

    pub fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }

    pub fn into_tool_calls(self) -> Vec<crate::types::ToolCall> {
        let mut sorted: Vec<_> = self.calls.into_iter().collect();
        sorted.sort_by_key(|(i, _)| *i);

        let mut seen_ids = std::collections::HashSet::new();

        sorted
            .into_iter()
            .filter_map(|(i, partial)| {
                let mut id = partial
                    .id
                    .unwrap_or_else(|| format!("call_{}", uuid::Uuid::new_v4()));

                while !seen_ids.insert(id.clone()) {
                    id = format!("{}_{}", id, i);
                }

                Some(crate::types::ToolCall {
                    id,
                    call_type: "function".to_string(),
                    function: crate::types::FunctionCall {
                        name: partial.function_name?,
                        arguments: partial.arguments,
                    },
                })
            })
            .collect()
    }
}

enum PathHintScan {
    Found(String),
    /// Found a path key at byte offset `rel_pos`, awaiting closing quote in next delta.
    PendingAt(usize),
    NotFound,
}

fn scan_path_hint_incremental(slice: &str) -> PathHintScan {
    let mut earliest_pending: Option<usize> = None;
    for key in ["\"path\"", "\"file_path\"", "\"file\""] {
        let mut offset = 0usize;
        while let Some(rel) = slice[offset..].find(key) {
            let key_pos = offset + rel;
            let after_key = &slice[key_pos + key.len()..];
            let trimmed = after_key.trim_start();
            if trimmed.is_empty() {
                earliest_pending = Some(earliest_pending.map_or(key_pos, |e| e.min(key_pos)));
                break;
            }
            let Some(after_colon) = trimmed.strip_prefix(':') else {
                offset = key_pos + key.len();
                continue;
            };
            let after_colon = after_colon.trim_start();
            if after_colon.is_empty() {
                earliest_pending = Some(earliest_pending.map_or(key_pos, |e| e.min(key_pos)));
                break;
            }
            let Some(after_quote) = after_colon.strip_prefix('"') else {
                offset = key_pos + key.len();
                continue;
            };
            let mut out = String::new();
            let mut chars = after_quote.chars();
            let mut closed = false;
            while let Some(c) = chars.next() {
                match c {
                    '\\' => match chars.next() {
                        Some(n) => out.push(n),
                        None => {
                            earliest_pending =
                                Some(earliest_pending.map_or(key_pos, |e| e.min(key_pos)));
                            break;
                        }
                    },
                    '"' => {
                        closed = true;
                        break;
                    }
                    _ => out.push(c),
                }
            }
            if closed {
                if !out.is_empty() {
                    return PathHintScan::Found(out);
                }
                offset = key_pos + key.len();
            } else {
                earliest_pending = Some(earliest_pending.map_or(key_pos, |e| e.min(key_pos)));
                break;
            }
        }
    }
    match earliest_pending {
        Some(pos) => PathHintScan::PendingAt(pos),
        None => PathHintScan::NotFound,
    }
}

/// Best-effort extract of `"path"` / `"file_path"` from a partial JSON args
/// string. Does not require the full object to be valid JSON.
pub fn extract_path_hint(partial_args: &str) -> Option<String> {
    match scan_path_hint_incremental(partial_args) {
        PathHintScan::Found(v) => Some(v),
        _ => None,
    }
}

// ── Token accumulator (IPC debouncer) ───────────────────────────────

/// Default flush cadence ≈ one display frame (60fps). Keeps UI updates smooth
/// while still coalescing per-token IPC fan-out.
const DEFAULT_MAX_INTERVAL: std::time::Duration = std::time::Duration::from_millis(16);
/// Cap burst size so a fast model emits at most ~1 frame-sized chunk per 16ms
/// without flooding JSONL / IPC with 4-5 tiny envelopes inside a single frame.
const DEFAULT_MAX_CHARS: usize = 192;

/// Time-and-size based accumulator that batches streaming text/thinking
/// deltas before emitting them, cutting IPC fan-out vs per-token emits.
///
/// A flush is triggered when:
/// 1. `max_interval` has elapsed since the last flush (default 16ms ~ 60fps), or
/// 2. `max_chars` of pending text has accumulated (default 64), or
/// 3. `force_flush()` is called (e.g. on `StreamEvent::Done`).
///
/// Callers should also select on [`Self::pending_flush_delay`] so pending text
/// is emitted on the interval even when the upstream SSE pauses mid-burst.
///
/// Pending text and thinking are tracked separately so they don't get mixed.
pub struct TokenAccumulator {
    text: String,
    thinking: String,
    last_flush: std::time::Instant,
    max_interval: std::time::Duration,
    max_chars: usize,
}

impl TokenAccumulator {
    pub fn new() -> Self {
        Self::with_params(DEFAULT_MAX_INTERVAL, DEFAULT_MAX_CHARS)
    }

    pub fn with_params(max_interval: std::time::Duration, max_chars: usize) -> Self {
        Self {
            text: String::new(),
            thinking: String::new(),
            last_flush: std::time::Instant::now(),
            max_interval,
            max_chars,
        }
    }

    pub fn push_text(&mut self, delta: &str) {
        self.text.push_str(delta);
    }

    pub fn push_thinking(&mut self, delta: &str) {
        self.thinking.push_str(delta);
    }

    pub fn has_pending(&self) -> bool {
        !self.text.is_empty() || !self.thinking.is_empty()
    }

    /// Remaining time until the interval flush is due, if anything is pending.
    /// `Some(0)` means flush immediately (interval already elapsed).
    pub fn pending_flush_delay(&self) -> Option<std::time::Duration> {
        if !self.has_pending() {
            return None;
        }
        Some(
            self.max_interval
                .checked_sub(self.last_flush.elapsed())
                .unwrap_or(std::time::Duration::ZERO),
        )
    }

    pub fn should_flush(&self) -> bool {
        let total = self.text.len() + self.thinking.len();
        total >= self.max_chars || self.last_flush.elapsed() >= self.max_interval
    }

    /// Drain pending text/thinking into `(text, thinking)`, resetting the timer.
    /// Returns `None` if nothing is pending.
    pub fn flush(&mut self) -> Option<(String, String)> {
        if self.text.is_empty() && self.thinking.is_empty() {
            return None;
        }
        let text = std::mem::take(&mut self.text);
        let thinking = std::mem::take(&mut self.thinking);
        self.last_flush = std::time::Instant::now();
        Some((text, thinking))
    }

    /// Force a flush regardless of thresholds (e.g. on stream end).
    pub fn force_flush(&mut self) -> Option<(String, String)> {
        self.last_flush = std::time::Instant::now() - self.max_interval;
        self.flush()
    }
}

impl Default for TokenAccumulator {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod parse_sse_tests {
    use super::*;

    #[test]
    fn finish_reason_stop_without_usage_preserves_content() {
        let data = r#"{"choices":[{"index":0,"delta":{"content":"Shenzhen is 28°C."},"finish_reason":"stop"}]}"#;
        let events = parse_sse_data(data).unwrap();
        assert!(
            matches!(events.first(), Some(StreamEvent::TextDelta(s)) if s == "Shenzhen is 28°C.")
        );
    }

    #[test]
    fn final_content_chunk_does_not_drop_cache_usage() {
        let data = r#"{"choices":[{"index":0,"delta":{"content":"done"},"finish_reason":"stop"}],"usage":{"prompt_cache_hit_tokens":10,"prompt_cache_miss_tokens":5}}"#;
        let events = parse_sse_data(data).unwrap();
        assert_eq!(events.len(), 2);
        assert!(matches!(events.first(), Some(StreamEvent::TextDelta(s)) if s == "done"));
        assert!(matches!(
            events.get(1),
            Some(StreamEvent::CompleteWithUsage {
                prompt_cache_hit_tokens: Some(10),
                prompt_cache_miss_tokens: Some(5),
            })
        ));
    }

    #[test]
    fn finish_reason_stop_without_usage_preserves_reasoning() {
        let data = r#"{"choices":[{"index":0,"delta":{"reasoning_content":"Let me summarize."},"finish_reason":"stop"}]}"#;
        let events = parse_sse_data(data).unwrap();
        assert!(
            matches!(events.first(), Some(StreamEvent::ThinkingDelta(s)) if s == "Let me summarize.")
        );
    }

    #[test]
    fn finish_reason_alone_returns_complete_with_usage() {
        let data = r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_cache_hit_tokens":10,"prompt_cache_miss_tokens":5}}"#;
        let events = parse_sse_data(data).unwrap();
        assert!(matches!(
            events.first(),
            Some(StreamEvent::CompleteWithUsage {
                prompt_cache_hit_tokens: Some(10),
                prompt_cache_miss_tokens: Some(5),
            })
        ));
    }

    #[test]
    fn usage_only_chunk_with_empty_choices_is_not_dropped() {
        let data = r#"{"choices":[],"usage":{"prompt_tokens":100,"prompt_tokens_details":{"cached_tokens":75}}}"#;
        let events = parse_sse_data(data).unwrap();
        assert!(matches!(
            events.first(),
            Some(StreamEvent::CompleteWithUsage {
                prompt_cache_hit_tokens: Some(75),
                prompt_cache_miss_tokens: Some(25),
            })
        ));
    }

    #[test]
    fn anthropic_cache_usage_is_normalized() {
        let data = r#"{"type":"message_start","message":{"usage":{"input_tokens":20,"cache_creation_input_tokens":10,"cache_read_input_tokens":70}}}"#;
        let events = parse_sse_data(data).unwrap();
        assert!(matches!(
            events.first(),
            Some(StreamEvent::CacheUsage {
                prompt_cache_hit_tokens: Some(70),
                prompt_cache_miss_tokens: Some(30),
            })
        ));
    }

    #[test]
    fn openai_responses_cache_usage_is_read_from_completed_response() {
        let data = r#"{"type":"response.completed","response":{"usage":{"input_tokens":100,"input_tokens_details":{"cached_tokens":80}}}}"#;
        let events = parse_sse_data(data).unwrap();
        assert!(matches!(
            events.first(),
            Some(StreamEvent::CompleteWithUsage {
                prompt_cache_hit_tokens: Some(80),
                prompt_cache_miss_tokens: Some(20),
            })
        ));
    }

    #[test]
    fn openai_responses_parallel_function_calls_keep_distinct_output_indices() {
        let added_0 = r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","call_id":"call_a","name":"read_file","arguments":""}}"#;
        let added_1 = r#"{"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","call_id":"call_b","name":"read_file","arguments":""}}"#;
        let done_0 = r#"{"type":"response.output_item.done","output_index":0,"item":{"type":"function_call","call_id":"call_a","name":"read_file","arguments":"{\"path\":\"a.rs\"}"}}"#;
        let done_1 = r#"{"type":"response.output_item.done","output_index":1,"item":{"type":"function_call","call_id":"call_b","name":"read_file","arguments":"{\"path\":\"b.rs\"}"}}"#;

        let mut acc = ToolCallAccumulator::new();
        for chunk in [added_0, added_1, done_0, done_1] {
            for ev in parse_sse_data(chunk).unwrap() {
                acc.push(ev);
            }
        }
        let calls = acc.into_tool_calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].id, "call_a");
        assert_eq!(calls[0].function.arguments, r#"{"path":"a.rs"}"#);
        assert_eq!(calls[1].id, "call_b");
        assert_eq!(calls[1].function.arguments, r#"{"path":"b.rs"}"#);
    }

    #[test]
    fn chat_completions_multiple_tool_calls_in_single_chunk_are_all_preserved() {
        let chunk1 = r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"c0","function":{"name":"read_file","arguments":"{\"path\":"}},{"index":1,"id":"c1","function":{"name":"grep","arguments":"{\"pattern\":"}}]}}]}"#;
        let chunk2 = r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.rs\"}"}},{"index":1,"function":{"arguments":"\"foo\"}"}}]},"finish_reason":"tool_calls"}]}"#;

        let mut acc = ToolCallAccumulator::new();
        for ev in parse_sse_data(chunk1)
            .unwrap()
            .into_iter()
            .chain(parse_sse_data(chunk2).unwrap())
        {
            acc.push(ev);
        }
        let calls = acc.into_tool_calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].id, "c0");
        assert_eq!(calls[0].function.name, "read_file");
        assert_eq!(calls[0].function.arguments, r#"{"path":"a.rs"}"#);
        assert_eq!(calls[1].id, "c1");
        assert_eq!(calls[1].function.name, "grep");
        assert_eq!(calls[1].function.arguments, r#"{"pattern":"foo"}"#);
    }

    #[test]
    fn chat_completions_multiple_tool_calls_without_index_use_positional_fallback() {
        let chunk = r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"id":"c0","function":{"name":"a","arguments":"{}"}},{"id":"c1","function":{"name":"b","arguments":"{}"}}]}}]}"#;
        let events = parse_sse_data(chunk).unwrap();
        assert_eq!(events.len(), 2);
        assert!(
            matches!(&events[0], StreamEvent::ToolCallDelta { index: 0, id: Some(id), .. } if id == "c0")
        );
        assert!(
            matches!(&events[1], StreamEvent::ToolCallDelta { index: 1, id: Some(id), .. } if id == "c1")
        );
    }

    #[test]
    fn cache_usage_tokens_supports_openai_chat_and_responses_shapes() {
        let chat = serde_json::json!({
            "usage": {
                "prompt_tokens": 120,
                "prompt_tokens_details": { "cached_tokens": 90 }
            }
        });
        assert_eq!(cache_usage_tokens(&chat), Some((90, 30)));

        let chat_no_details = serde_json::json!({
            "usage": { "prompt_tokens": 50 }
        });
        assert_eq!(cache_usage_tokens(&chat_no_details), Some((0, 50)));

        let responses = serde_json::json!({
            "type": "response.completed",
            "usage": null,
            "response": {
                "usage": {
                    "input_tokens": 200,
                    "input_tokens_details": { "cached_tokens": 150 }
                }
            }
        });
        assert_eq!(cache_usage_tokens(&responses), Some((150, 50)));
    }

    #[test]
    fn output_tokens_are_parsed_across_openai_chat_responses_and_anthropic() {
        let chat_usage_only = r#"{"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":42,"prompt_tokens_details":{"cached_tokens":75}}}"#;
        let chat_events = parse_sse_data(chat_usage_only).unwrap();
        assert!(
            chat_events
                .iter()
                .any(|ev| matches!(ev, StreamEvent::OutputTokens(42)))
        );
        assert!(
            chat_events
                .iter()
                .any(|ev| matches!(ev, StreamEvent::CompleteWithUsage { .. }))
        );

        let responses_completed = r#"{"type":"response.completed","response":{"usage":{"input_tokens":100,"output_tokens":88,"input_tokens_details":{"cached_tokens":60}}}}"#;
        let resp_events = parse_sse_data(responses_completed).unwrap();
        assert!(
            resp_events
                .iter()
                .any(|ev| matches!(ev, StreamEvent::OutputTokens(88)))
        );
        assert!(
            resp_events
                .iter()
                .any(|ev| matches!(ev, StreamEvent::CompleteWithUsage { .. }))
        );

        let anthropic_delta = r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":137}}"#;
        let anth_events = parse_sse_data(anthropic_delta).unwrap();
        assert!(
            anth_events
                .iter()
                .any(|ev| matches!(ev, StreamEvent::OutputTokens(137)))
        );
        assert!(
            anth_events
                .iter()
                .any(|ev| matches!(ev, StreamEvent::FinishReason))
        );
    }

    #[tokio::test]
    async fn sse_parser_multibyte_utf8_truncation_never_panics() {
        use futures::StreamExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Construct a JSON error payload > 350 bytes where multi-byte '金' (3 bytes)
        // and '😀' (4 bytes) sit right across byte offsets 200 and 300.
        let prefix = r#"{"error":""#;
        let padding_199 = "a".repeat(199 - prefix.len());
        let padding_to_299 = "b".repeat(299 - prefix.len() - padding_199.len() - "金".len());
        let json_err = format!(r#"{prefix}{padding_199}金{padding_to_299}😀tail"}}"#);
        assert!(!json_err.is_char_boundary(200));
        assert!(!json_err.is_char_boundary(300));

        // Also test an SSE `data: ` line > 300 bytes with '金' straddling byte 200.
        let sse_prefix = r#"{"choices":[{"index":0,"delta":{"content":""#;
        let sse_pad = "x".repeat(199 - sse_prefix.len());
        let sse_tail = "y".repeat(150);
        let sse_payload =
            format!(r#"{sse_prefix}{sse_pad}金{sse_tail}"}},"finish_reason":null}}]}}"#);
        assert!(!sse_payload.is_char_boundary(200));
        let sse_wire = format!("data: {sse_payload}\n\ndata: [DONE]\n\n");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_err_body = json_err.clone();
        tokio::spawn(async move {
            // Serve 1) non-SSE JSON error body, 2) valid SSE > 300 bytes.
            for (ct, body) in [
                ("text/event-stream", server_err_body),
                ("text/event-stream", sse_wire),
            ] {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = [0u8; 1024];
                    let _ = sock.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            }
        });

        let client = reqwest::Client::new();
        let resp1 = client
            .get(format!("http://{addr}/err"))
            .send()
            .await
            .unwrap();
        let mut stream1 = Box::pin(SseParser::parse_stream(resp1));
        let err = stream1
            .next()
            .await
            .expect("expected error event")
            .expect_err("non-SSE JSON should produce an error without panicking");
        assert!(err.to_string().contains("API returned non-SSE response:"));

        let resp2 = client
            .get(format!("http://{addr}/sse"))
            .send()
            .await
            .unwrap();
        let mut stream2 = Box::pin(SseParser::parse_stream(resp2));
        let first = stream2.next().await.unwrap().unwrap();
        assert!(matches!(first, StreamEvent::TextDelta(ref t) if t.contains('金')));
        let done = stream2.next().await.unwrap().unwrap();
        assert!(matches!(done, StreamEvent::Done));
    }
}

#[cfg(test)]
mod accumulator_tests {
    use super::*;

    #[test]
    fn flush_when_empty_returns_none() {
        let mut acc = TokenAccumulator::new();
        assert!(acc.flush().is_none());
    }

    #[test]
    fn flush_drains_pending_text() {
        let mut acc = TokenAccumulator::new();
        acc.push_text("hello ");
        acc.push_text("world");
        let (text, thinking) = acc.force_flush().unwrap();
        assert_eq!(text, "hello world");
        assert!(thinking.is_empty());
        assert!(acc.flush().is_none());
    }

    #[test]
    fn text_and_thinking_kept_separate() {
        let mut acc = TokenAccumulator::new();
        acc.push_text("answer");
        acc.push_thinking("reasoning");
        let (text, thinking) = acc.force_flush().unwrap();
        assert_eq!(text, "answer");
        assert_eq!(thinking, "reasoning");
    }

    #[test]
    fn should_flush_by_size() {
        let mut acc = TokenAccumulator::with_params(std::time::Duration::from_secs(60), 10);
        acc.push_text("1234567890");
        assert!(acc.should_flush());
    }

    #[test]
    fn should_not_flush_below_thresholds() {
        let mut acc = TokenAccumulator::with_params(std::time::Duration::from_secs(60), 1000);
        acc.push_text("short");
        assert!(!acc.should_flush());
    }

    #[test]
    fn pending_flush_delay_none_when_empty() {
        let acc = TokenAccumulator::new();
        assert!(acc.pending_flush_delay().is_none());
        assert!(!acc.has_pending());
    }

    #[test]
    fn pending_flush_delay_tracks_interval() {
        let mut acc = TokenAccumulator::with_params(std::time::Duration::from_millis(30), 1000);
        acc.push_text("x");
        let delay = acc.pending_flush_delay().unwrap();
        assert!(delay <= std::time::Duration::from_millis(30));
        assert!(acc.has_pending());
    }
}

#[cfg(test)]
mod tool_preparing_tests {
    use super::*;

    #[test]
    fn extract_path_from_partial_json() {
        assert_eq!(
            extract_path_hint(r#"{"path": "src/App.tsx", "content":"#),
            Some("src/App.tsx".into())
        );
        assert_eq!(
            extract_path_hint(r#"{"file_path":"/tmp/a.rs""#),
            Some("/tmp/a.rs".into())
        );
        assert_eq!(extract_path_hint(r#"{"content":"hello"}"#), None);
    }

    #[test]
    fn extract_path_incomplete_string() {
        // Incomplete quote — wait until closed
        assert_eq!(extract_path_hint(r#"{"path": "src/App"#), None);
        assert_eq!(
            extract_path_hint(r#"{"path": "src/App.tsx""#),
            Some("src/App.tsx".into())
        );
    }

    #[test]
    fn notify_on_first_name_then_path_not_every_delta() {
        let mut acc = ToolCallAccumulator::new();
        let n1 = acc.push(StreamEvent::ToolCallDelta {
            index: 0,
            id: Some("c1".into()),
            function_name: Some("write_file".into()),
            arguments_delta: Some(r#"{"pa"#.into()),
        });
        assert!(n1.is_some());
        assert_eq!(n1.as_ref().unwrap().name.as_deref(), Some("write_file"));
        assert!(n1.as_ref().unwrap().hint_path.is_none());

        // Incomplete path — no notify
        let n2 = acc.push(StreamEvent::ToolCallDelta {
            index: 0,
            id: None,
            function_name: None,
            arguments_delta: Some(r#"th": "src/main.rs"#.into()),
        });
        assert!(n2.is_none());

        // Closing quote completes path — notify once
        let n3 = acc.push(StreamEvent::ToolCallDelta {
            index: 0,
            id: None,
            function_name: None,
            arguments_delta: Some(r#"""#.into()),
        });
        assert!(n3.is_some());
        assert_eq!(
            n3.as_ref().unwrap().hint_path.as_deref(),
            Some("src/main.rs")
        );

        // Content deltas — no further notify
        let n4 = acc.push(StreamEvent::ToolCallDelta {
            index: 0,
            id: None,
            function_name: None,
            arguments_delta: Some(r#", "content": "aaaa""#.into()),
        });
        assert!(n4.is_none());
    }

    #[test]
    fn second_tool_index_notifies_separately() {
        let mut acc = ToolCallAccumulator::new();
        let _ = acc.push(StreamEvent::ToolCallDelta {
            index: 0,
            id: Some("c0".into()),
            function_name: Some("write_file".into()),
            arguments_delta: Some(r#"{"path":"a.ts"}"#.into()),
        });
        let n = acc.push(StreamEvent::ToolCallDelta {
            index: 1,
            id: Some("c1".into()),
            function_name: Some("write_file".into()),
            arguments_delta: Some(r#"{"path":"b.ts"}"#.into()),
        });
        let n = n.expect("second index should notify");
        assert_eq!(n.index, 1);
        assert_eq!(n.hint_path.as_deref(), Some("b.ts"));
    }

    #[test]
    fn tool_call_accumulator_handles_split_path_key_and_large_streaming_payload_in_linear_time() {
        let mut acc = ToolCallAccumulator::new();
        // Split `"file_path": "src/main.rs"` across awkward chunk boundaries.
        let _ = acc.push(StreamEvent::ToolCallDelta {
            index: 0,
            id: Some("call_big".into()),
            function_name: Some("write_file".into()),
            arguments_delta: Some(r#"{"content": ""#.into()),
        });
        // Stream 40 KB of content in 2,000 tiny 20-byte chunks BEFORE the path key appears.
        let t0 = std::time::Instant::now();
        for _ in 0..2_000 {
            let n = acc.push(StreamEvent::ToolCallDelta {
                index: 0,
                id: None,
                function_name: None,
                arguments_delta: Some("0123456789abcdefghij".into()),
            });
            assert!(n.is_none());
        }
        // Now emit `"file_path"` split mid-key and mid-value.
        assert!(
            acc.push(StreamEvent::ToolCallDelta {
                index: 0,
                id: None,
                function_name: None,
                arguments_delta: Some(r#"", "file_"#.into()),
            })
            .is_none()
        );
        assert!(
            acc.push(StreamEvent::ToolCallDelta {
                index: 0,
                id: None,
                function_name: None,
                arguments_delta: Some(r#"path": "src/"#.into()),
            })
            .is_none()
        );
        let found = acc
            .push(StreamEvent::ToolCallDelta {
                index: 0,
                id: None,
                function_name: None,
                arguments_delta: Some(r#"main.rs"}"#.into()),
            })
            .expect("should emit hint_path once closing quote arrives");
        assert_eq!(found.hint_path.as_deref(), Some("src/main.rs"));
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(250),
            "incremental scan should be O(N), took {:?}",
            t0.elapsed()
        );
    }
}
