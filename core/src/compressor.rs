//! 5-stage compression pipeline for long context windows.
//!
//! Architecture:
//! ```text
//! Stage 1: snipCompact     — truncate tool results > budget
//! Stage 2: dedupCompact    — collapse duplicate tool outputs
//! Stage 3: chunkCompact    — merge tool_call + tool_result pairs
//! Stage 4: summaryCompact  — LLM-generated structured summary
//! Stage 5: gradientCompact — age-tiered compression (recent=raw, old=summary)
//! ```
//!
//! Stages run in order: 1→2→3→4→5. Each stage reduces token count.
//! The pipeline stops early if tokens are already under threshold.

use crate::types::Message;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// Tool-result truncation (Stage 1) delegates to `hygiene::policy`, shared with
// the hygiene layer so L2 (request) and L3 (persistent history) stay identical.

// ── Compression metrics ──────────────────────────────────────────────

/// Result of running the compression pipeline.
#[derive(Debug, Clone)]
pub struct CompressionResult {
    /// Which stages ran.
    pub stages_ran: Vec<&'static str>,
    /// Tokens before compression.
    pub tokens_before: usize,
    /// Tokens after compression.
    pub tokens_after: usize,
    /// Messages before compression.
    pub messages_before: usize,
    /// Messages after compression.
    pub messages_after: usize,
}

impl CompressionResult {
    pub fn savings_percent(&self) -> f64 {
        if self.tokens_before == 0 {
            return 0.0;
        }
        (1.0 - self.tokens_after as f64 / self.tokens_before as f64) * 100.0
    }

    pub fn summary(&self) -> String {
        format!(
            "Compressed {} → {} messages ({} → {} tokens, {:.0}% saved). Stages: [{}]",
            self.messages_before,
            self.messages_after,
            self.tokens_before,
            self.tokens_after,
            self.savings_percent(),
            self.stages_ran.join(", ")
        )
    }
}

// ── Stage 4: Rolling structured summary (PLAN-0016) ─────────────────

/// Stable prefix for the single RollingSummary assistant message in the model window.
pub const ROLLING_SUMMARY_PREFIX: &str = "[RollingSummary]";

const MAX_DECISIONS: usize = 12;
const MAX_FACTS: usize = 8;
const MAX_NOTES: usize = 6;
const MAX_ERRORS: usize = 8;
const MAX_FILES_PER_BUCKET: usize = 40;

/// File paths in a rolling summary (deterministic merge + ledger).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SummaryFiles {
    #[serde(default)]
    pub read: Vec<String>,
    #[serde(default)]
    pub wrote: Vec<String>,
    #[serde(default)]
    pub deleted: Vec<String>,
}

/// Structured rolling summary — decisions / facts / errors / files.
/// Does **not** duplicate Goal/Progress (live todo + EXECUTION STATE owns that).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TurnSummary {
    #[serde(default)]
    pub goal: Option<String>,
    #[serde(default)]
    pub decisions: Vec<String>,
    #[serde(default)]
    pub files: SummaryFiles,
    #[serde(default)]
    pub errors_open: Vec<String>,
    #[serde(default)]
    pub facts: Vec<String>,
    #[serde(default)]
    pub notes: Vec<String>,
}

/// Alias used in docs / call sites that speak in PLAN-0016 terms.
pub type RollingSummary = TurnSummary;

impl TurnSummary {
    /// Build a context string from the summary (capped lists).
    pub fn to_context_string(&self) -> String {
        let mut parts = Vec::new();

        if let Some(goal) = self
            .goal
            .as_ref()
            .map(|g| g.trim())
            .filter(|g| !g.is_empty())
        {
            parts.push(format!("Goal: {goal}"));
        }

        if !self.decisions.is_empty() {
            parts.push(format!(
                "Decisions:\n{}",
                bullet_list(&self.decisions, MAX_DECISIONS)
            ));
        }

        let mut file_lines = Vec::new();
        if !self.files.wrote.is_empty() {
            file_lines.push(format!(
                "  wrote: {}",
                self.files
                    .wrote
                    .iter()
                    .take(MAX_FILES_PER_BUCKET)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !self.files.read.is_empty() {
            file_lines.push(format!(
                "  read: {}",
                self.files
                    .read
                    .iter()
                    .take(MAX_FILES_PER_BUCKET)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !self.files.deleted.is_empty() {
            file_lines.push(format!(
                "  deleted: {}",
                self.files
                    .deleted
                    .iter()
                    .take(MAX_FILES_PER_BUCKET)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !file_lines.is_empty() {
            parts.push(format!("Files:\n{}", file_lines.join("\n")));
        }

        if !self.errors_open.is_empty() {
            parts.push(format!(
                "Open errors:\n{}",
                bullet_list(&self.errors_open, MAX_ERRORS)
            ));
        }

        if !self.facts.is_empty() {
            parts.push(format!(
                "Key facts:\n{}",
                bullet_list(&self.facts, MAX_FACTS)
            ));
        }

        if !self.notes.is_empty() {
            parts.push(format!("Notes:\n{}", bullet_list(&self.notes, MAX_NOTES)));
        }

        parts.join("\n")
    }

    /// Render as the model-window RollingSummary message body.
    pub fn to_message_content(&self) -> String {
        format!("{ROLLING_SUMMARY_PREFIX}\n{}", self.to_context_string())
    }

    /// Parse a RollingSummary (or legacy `[Compressed turns…]`) assistant message.
    pub fn parse_from_message(content: &str) -> Option<Self> {
        let trimmed = content.trim();
        if let Some(rest) = trimmed.strip_prefix(ROLLING_SUMMARY_PREFIX) {
            return Some(parse_context_string(rest.trim()));
        }
        if trimmed.starts_with("[Compressed turns") || trimmed.starts_with("[Context summary of ") {
            // Best-effort: treat remaining body as free text notes.
            let body = trimmed.lines().skip(1).collect::<Vec<_>>().join("\n");
            if body.trim().is_empty() {
                return Some(Self::default());
            }
            return Some(Self {
                notes: vec![truncate_str(body.trim(), 500)],
                ..Self::default()
            });
        }
        None
    }

    /// Generate a prompt asking an LLM for a **delta** summary of old turns.
    /// File paths are filled deterministically from the ledger — do not invent them.
    pub fn prompt_for_llm(turns_text: &str) -> String {
        Self::prompt_for_llm_with_focus(turns_text, None)
    }

    /// Like [`Self::prompt_for_llm`], optionally prioritizing user-provided focus
    /// instructions (e.g. from `/compact <focus>`).
    pub fn prompt_for_llm_with_focus(turns_text: &str, focus: Option<&str>) -> String {
        let focus_block = focus
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|f| {
                format!(
                    "\n- User preservation focus (prioritize keeping these details in decisions/facts/notes): {f}"
                )
            })
            .unwrap_or_default();
        format!(
            r#"Summarize the following conversation turns into a structured JSON delta.
Be concise. Extract only what matters for continuing the work.

Rules:
- Do NOT invent Done/In Progress / todo checklists (progress lives elsewhere).
- Do NOT invent file paths (leave files empty or omit; the runtime merges a file ledger).
- Prefer short bullets. Cap each list at a handful of items.{focus_block}

{{
  "goal": "optional one-liner if the user goal is clear, else null",
  "decisions": ["non-obvious choices that cannot be inferred from files alone"],
  "files": {{ "read": [], "wrote": [], "deleted": [] }},
  "errors_open": ["still-open errors or problems"],
  "facts": ["important discoveries"],
  "notes": ["rare: user constraints, env quirks"]
}}

Conversation:
{turns_text}

Return ONLY valid JSON, no other text."#
        )
    }
}

fn bullet_list(items: &[String], cap: usize) -> String {
    items
        .iter()
        .take(cap)
        .map(|d| format!("  • {d}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn truncate_str(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let end = crate::util::floor_char_boundary(s, max);
    format!("{}…", &s[..end])
}

/// Parse `to_context_string` output so a persisted RollingSummary round-trips
/// into structured fields (files / decisions / facts / …). Without this,
/// the next compact re-merge would drop structured file lists into freeform
/// notes and lose ledger continuity across runs.
fn parse_context_string(body: &str) -> TurnSummary {
    #[derive(Clone, Copy)]
    enum Section {
        Decisions,
        Files,
        Errors,
        Facts,
        Notes,
    }

    let mut summary = TurnSummary::default();
    let mut section: Option<Section> = None;

    for raw in body.lines() {
        let line = raw.trim_end();
        if let Some(goal) = line.strip_prefix("Goal: ") {
            let goal = goal.trim();
            if !goal.is_empty() {
                summary.goal = Some(goal.to_string());
            }
            section = None;
            continue;
        }
        match line {
            "Decisions:" => {
                section = Some(Section::Decisions);
                continue;
            }
            "Files:" => {
                section = Some(Section::Files);
                continue;
            }
            "Open errors:" => {
                section = Some(Section::Errors);
                continue;
            }
            "Key facts:" => {
                section = Some(Section::Facts);
                continue;
            }
            "Notes:" => {
                section = Some(Section::Notes);
                continue;
            }
            _ => {}
        }

        match section {
            Some(Section::Decisions) => {
                if let Some(item) = strip_bullet(line) {
                    summary.decisions.push(item);
                }
            }
            Some(Section::Files) => parse_file_bucket_line(line, &mut summary.files),
            Some(Section::Errors) => {
                if let Some(item) = strip_bullet(line) {
                    summary.errors_open.push(item);
                }
            }
            Some(Section::Facts) => {
                if let Some(item) = strip_bullet(line) {
                    summary.facts.push(item);
                }
            }
            Some(Section::Notes) => {
                if let Some(item) = strip_bullet(line) {
                    summary.notes.push(item);
                }
            }
            None => {}
        }
    }

    summary
}

fn strip_bullet(line: &str) -> Option<String> {
    let trimmed = line.trim();
    let item = trimmed
        .strip_prefix('•')
        .or_else(|| trimmed.strip_prefix("- "))
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(item.to_string())
}

fn parse_file_bucket_line(line: &str, files: &mut SummaryFiles) {
    let trimmed = line.trim();
    let (bucket, rest) = if let Some(rest) = trimmed.strip_prefix("wrote:") {
        (&mut files.wrote, rest)
    } else if let Some(rest) = trimmed.strip_prefix("read:") {
        (&mut files.read, rest)
    } else if let Some(rest) = trimmed.strip_prefix("deleted:") {
        (&mut files.deleted, rest)
    } else {
        return;
    };
    for path in rest.split(',') {
        let path = path.trim();
        if path.is_empty() {
            continue;
        }
        if !bucket.iter().any(|p| p == path) {
            bucket.push(path.to_string());
        }
    }
}

/// Merge prior rolling summary + LLM delta + deterministic file ledger.
///
/// File lists are owned by the ledger/merge logic — delta file fields are
/// unioned but ledger wins for wrote-over-read dominance.
pub fn merge_summary(
    old: &TurnSummary,
    delta: &TurnSummary,
    ledger: Option<&crate::runtime::FileLedger>,
) -> TurnSummary {
    use crate::runtime::file_ledger::merge_path_lists;

    let goal = delta
        .goal
        .as_ref()
        .map(|g| g.trim())
        .filter(|g| !g.is_empty())
        .map(|g| g.to_string())
        .or_else(|| old.goal.clone());

    let decisions = merge_unique_capped(&old.decisions, &delta.decisions, MAX_DECISIONS);
    let facts = merge_unique_capped(&old.facts, &delta.facts, MAX_FACTS);
    let notes = merge_unique_capped(&old.notes, &delta.notes, MAX_NOTES);
    let errors_open = merge_unique_capped(&old.errors_open, &delta.errors_open, MAX_ERRORS);

    let mut read = merge_path_lists(&old.files.read, &delta.files.read, MAX_FILES_PER_BUCKET);
    let mut wrote = merge_path_lists(&old.files.wrote, &delta.files.wrote, MAX_FILES_PER_BUCKET);
    let mut deleted = merge_path_lists(
        &old.files.deleted,
        &delta.files.deleted,
        MAX_FILES_PER_BUCKET,
    );

    if let Some(led) = ledger {
        read = merge_path_lists(&read, &led.read, MAX_FILES_PER_BUCKET);
        wrote = merge_path_lists(&wrote, &led.wrote, MAX_FILES_PER_BUCKET);
        deleted = merge_path_lists(&deleted, &led.deleted, MAX_FILES_PER_BUCKET);
    }

    // wrote dominates read; deleted removes from both.
    for d in &deleted {
        read.retain(|r| r != d);
        wrote.retain(|w| w != d);
    }
    for w in &wrote {
        read.retain(|r| r != w);
    }

    TurnSummary {
        goal,
        decisions,
        files: SummaryFiles {
            read,
            wrote,
            deleted,
        },
        errors_open,
        facts,
        notes,
    }
}

fn merge_unique_capped(a: &[String], b: &[String], cap: usize) -> Vec<String> {
    let mut out = Vec::new();
    for item in a.iter().chain(b.iter()) {
        let t = item.trim();
        if t.is_empty() {
            continue;
        }
        if out.iter().any(|x: &String| x.eq_ignore_ascii_case(t)) {
            continue;
        }
        out.push(t.to_string());
    }
    while out.len() > cap {
        out.remove(0);
    }
    out
}

/// Assistant acknowledgement inserted before a single-turn RollingSummary to keep
/// User -> Assistant -> User alternation valid across all providers.
pub const COMPACT_STEPS_ACK: &str = "[Earlier working steps compacted]";
/// Assistant acknowledgement inserted after a leading multi-turn RollingSummary when
/// the kept suffix starts with a User message.
pub const COMPACT_TURNS_ACK: &str = "[Earlier conversation summarized]";

/// Whether a message is a compaction summary (`[RollingSummary]`, legacy
/// `[Compressed turns…]`, or `[Context summary of …]`) regardless of role.
pub fn is_rolling_summary_message(msg: &Message) -> bool {
    msg.content.as_deref().is_some_and(|c| {
        let trimmed = c.trim_start();
        trimmed.starts_with(ROLLING_SUMMARY_PREFIX)
            || trimmed.starts_with("[Compressed turns")
            || trimmed.starts_with("[Context summary of ")
    })
}

/// Whether a message is a synthetic assistant compaction acknowledgement.
pub fn is_compact_ack_message(msg: &Message) -> bool {
    msg.role == crate::types::Role::Assistant
        && msg.tool_calls.as_ref().is_none_or(|c| c.is_empty())
        && msg.content.as_deref().is_some_and(|c| {
            let trimmed = c.trim();
            trimmed == COMPACT_STEPS_ACK || trimmed == COMPACT_TURNS_ACK
        })
}

/// Whether a message is a real `Role::User` turn (not a synthetic compaction summary).
pub fn is_real_user_message(msg: &Message) -> bool {
    msg.role == crate::types::Role::User && !is_rolling_summary_message(msg)
}

/// Locate an existing summary message in the leading prefix of the model window.
pub fn find_rolling_summary_index(messages: &[Message]) -> Option<usize> {
    messages
        .iter()
        .take(4)
        .position(is_rolling_summary_message)
}

/// Find an existing RollingSummary message at the front of the model window
/// (regardless of whether it is stored as `User` or legacy `Assistant`).
pub fn find_rolling_summary(messages: &[Message]) -> Option<TurnSummary> {
    find_rolling_summary_index(messages).and_then(|idx| {
        messages[idx]
            .content
            .as_deref()
            .and_then(TurnSummary::parse_from_message)
    })
}

/// End index of any leading summary header (either `[User(summary), Assistant(ack)?]`
/// in multi-turn mode, or `[User(task), Assistant(ack)?, User(summary)]` in single-turn mode).
/// Returns `0` when no summary header is present.
pub fn summary_prefix_end(messages: &[Message]) -> usize {
    if messages.first().is_some_and(is_rolling_summary_message) {
        if messages.get(1).is_some_and(is_compact_ack_message) {
            2
        } else {
            1
        }
    } else if messages.first().is_some_and(is_real_user_message) {
        if messages.get(1).is_some_and(is_compact_ack_message)
            && messages.get(2).is_some_and(is_rolling_summary_message)
        {
            3
        } else if messages.get(1).is_some_and(is_rolling_summary_message) {
            2
        } else {
            0
        }
    } else {
        0
    }
}

/// Partition `messages` into contiguous atomic ranges so every `Role::Assistant`
/// with non-empty `tool_calls` stays paired with all immediately following
/// `Role::Tool` messages.
pub fn partition_atomic_groups(messages: &[Message]) -> Vec<std::ops::Range<usize>> {
    let mut groups = Vec::new();
    let mut i = 0;
    while i < messages.len() {
        let has_calls = messages[i].role == crate::types::Role::Assistant
            && messages[i]
                .tool_calls
                .as_ref()
                .is_some_and(|calls| !calls.is_empty());
        if has_calls {
            let mut end = i + 1;
            while end < messages.len() && messages[end].role == crate::types::Role::Tool {
                end += 1;
            }
            groups.push(i..end);
            i = end;
        } else {
            groups.push(i..(i + 1));
            i += 1;
        }
    }
    groups
}

/// Validate conversation message topology across OpenAI, Anthropic, and Gemini:
/// (a) if non-empty, first message is `Role::User`,
/// (b) no orphaned `Role::Tool` without preceding `Role::Assistant` with matching `tool_call_id`,
/// (c) every `Assistant` `tool_calls` entry is immediately satisfied by `Role::Tool` results.
pub fn is_valid_message_topology(messages: &[Message]) -> bool {
    if messages.is_empty() {
        return true;
    }
    if messages[0].role != crate::types::Role::User {
        return false;
    }
    let mut i = 0;
    while i < messages.len() {
        let msg = &messages[i];
        match msg.role {
            crate::types::Role::Assistant => {
                if let Some(calls) = msg.tool_calls.as_ref().filter(|c| !c.is_empty()) {
                    let mut remaining: Vec<&str> =
                        calls.iter().map(|tc| tc.id.as_str()).collect();
                    let mut j = i + 1;
                    while j < messages.len() && messages[j].role == crate::types::Role::Tool {
                        let Some(id) = messages[j].tool_call_id.as_deref() else {
                            return false;
                        };
                        let Some(pos) = remaining.iter().position(|&expected| expected == id)
                        else {
                            return false;
                        };
                        remaining.remove(pos);
                        j += 1;
                    }
                    if !remaining.is_empty() {
                        return false;
                    }
                    i = j;
                } else {
                    i += 1;
                }
            }
            crate::types::Role::Tool => return false,
            crate::types::Role::User | crate::types::Role::System => {
                i += 1;
            }
        }
    }
    true
}

// ── Compression pipeline ─────────────────────────────────────────────

/// The compression pipeline operates on a slice/vec of messages.
pub struct Compressor {
    /// Legacy tool-result budget field. Actual truncation is driven by
    /// `hygiene::policy` (per-tool-kind budgets) since PLAN-0008; retained for
    /// API compatibility but no longer gates snipCompact.
    pub tool_result_budget: usize,
    /// Threshold ratio: if tokens > max_tokens * threshold, start compressing.
    pub auto_compact_threshold: f64,
    /// Target ratio: compress until tokens < max_tokens * target.
    pub target_ratio: f64,
    /// How many recent messages to keep raw in gradientCompact.
    pub gradient_keep_recent: usize,
    /// How many semi-recent messages get snipCompact in gradientCompact.
    pub gradient_snip_range: usize,
    /// Max token budget for the tool catalog segment in the frozen system
    /// prompt. Large tool catalogs inflate the stable prefix and increase
    /// the constant attention overhead. When set (>0), tool descriptions
    /// beyond this budget are truncated from the catalog.
    pub max_tool_catalog_tokens: usize,
}

/// Index of the latest real User task. Messages from this boundary onward are
/// the active ReAct turn and must remain structurally intact.
fn active_turn_start(messages: &[Message]) -> usize {
    messages
        .iter()
        .rposition(is_real_user_message)
        .unwrap_or(messages.len())
}

/// Exclusive upper index for `snip_compact` / `dedup_compact`.
///
/// - When no real `User` exists (synthetic unit fixtures), covers all messages.
/// - In multi-turn history, covers everything before the latest real `User` AND
///   any tool groups inside the active turn older than `keep_recent_groups`.
/// - In single-turn ReAct (`active_start == 0`), covers tool groups older than
///   the most recent `keep_recent_groups` atomic groups.
fn snip_dedup_end(messages: &[Message], keep_recent_groups: usize) -> usize {
    let active_start = active_turn_start(messages);
    if active_start == messages.len() {
        return messages.len();
    }
    let body_start = if active_start == 0 {
        summary_prefix_end(messages).max(1)
    } else {
        active_start + 1
    };
    if body_start >= messages.len() {
        return active_start;
    }
    let groups = partition_atomic_groups(&messages[body_start..]);
    if groups.len() > keep_recent_groups {
        let protect_from = groups.len() - keep_recent_groups;
        body_start + groups[protect_from].start
    } else {
        active_start
    }
}

impl Default for Compressor {
    fn default() -> Self {
        Self {
            tool_result_budget: crate::hygiene::policy::INCIDENTAL_MAX_CHARS,
            auto_compact_threshold: 0.8,
            target_ratio: 0.45,
            gradient_keep_recent: 6,
            gradient_snip_range: 6,
            max_tool_catalog_tokens: 2000,
        }
    }
}

impl Compressor {
    pub fn new() -> Self {
        Self::default()
    }

    // ── Stage 1: snipCompact ────────────────────────────────────────

    /// Truncate tool results exceeding the budget.
    /// Delegates to the shared `hygiene::policy` so behaviour matches the
    /// hygiene layer (L2 == L3). See PLAN-0008.
    /// Returns the number of messages modified.
    pub fn snip_compact(&self, messages: &mut Vec<Message>) -> usize {
        let mut modified = 0;
        let limit = snip_dedup_end(messages, self.gradient_keep_recent);
        for msg in messages.iter_mut().take(limit) {
            if msg.role == crate::types::Role::Tool
                && let Some(ref content) = msg.content
                && let Some(truncated) =
                    crate::hygiene::policy::truncate_content(msg.name.as_deref(), content)
            {
                msg.content = Some(truncated);
                modified += 1;
            }
        }
        modified
    }

    // ── Stage 2: dedupCompact ───────────────────────────────────────

    /// Detect consecutive identical tool results and replace with references.
    /// E.g., three identical `read_file("main.rs")` → keep first, reference others.
    /// Returns the number of messages deduplicated.
    pub fn dedup_compact(&self, messages: &mut Vec<Message>) -> usize {
        let mut deduped = 0;
        let mut seen: HashMap<String, (usize, String)> = HashMap::new(); // content_hash → (msg_index, tool_name)
        let limit = snip_dedup_end(messages, self.gradient_keep_recent);

        for i in 0..limit {
            let (content, tool_name) = {
                let msg = &messages[i];
                if msg.role != crate::types::Role::Tool {
                    continue;
                }
                let content = match &msg.content {
                    Some(c) => c,
                    None => continue,
                };
                let name = msg.name.clone().unwrap_or_default();
                (content.clone(), name)
            };

            // Skip very short results (< 50 chars) — not worth deduping
            if content.len() < 50 {
                continue;
            }

            let hash_key = format!("{}::{}", tool_name, content);

            if let Some((first_idx, first_name)) = seen.get(&hash_key) {
                let truncated = truncate_preview(&content, 200);
                messages[i].content = Some(format!(
                    "[Same as #{} — {}... ({} chars)]",
                    first_idx + 1,
                    truncated,
                    content.len()
                ));
                let _ = first_name;
                deduped += 1;
            } else {
                seen.insert(hash_key, (i, tool_name));
            }
        }

        deduped
    }

    // ── Stage 3: chunkCompact ───────────────────────────────────────

    /// Merge consecutive tool_call → tool_result pairs into assistant-owned summaries.
    /// Only operates before the latest User boundary, preserving the entire
    /// active ReAct turn regardless of how many tool calls it contains.
    /// Returns the number of pairs merged.
    pub fn chunk_compact(&self, messages: &mut Vec<Message>) -> usize {
        let mut limit = active_turn_start(messages);
        let mut merged = 0;
        let mut i = 0;

        while i + 1 < limit {
            let (tool_name, tool_args, call_id) = {
                let msg = &messages[i];
                if msg.role != crate::types::Role::Assistant {
                    i += 1;
                    continue;
                }
                match &msg.tool_calls {
                    Some(calls) if calls.len() == 1 => {
                        let call = &calls[0];
                        (
                            call.function.name.clone(),
                            call.function.arguments.clone(),
                            call.id.clone(),
                        )
                    }
                    _ => {
                        i += 1;
                        continue;
                    }
                }
            };

            let next = &messages[i + 1];
            if next.role == crate::types::Role::Tool
                && next.tool_call_id.as_deref() == Some(&call_id)
            {
                let result = next.content.clone().unwrap_or_default();
                let result_preview = truncate_preview(&result, 500);

                // Tool output is untrusted and must not become a System message.
                let chunk = format!(
                    "[Tool: {} | Args: {}]\n→ Result: {}",
                    tool_name,
                    truncate_preview(&tool_args, 200),
                    result_preview
                );
                messages[i] = Message::assistant(&chunk);

                // Remove the tool result message
                messages.remove(i + 1);
                limit -= 1;
                merged += 1;
            }

            i += 1;
        }

        merged
    }

    // ── Stage 4: summaryCompact ─────────────────────────────────────

    /// Build text suitable for LLM summarization from old messages.
    /// Does NOT call the LLM — returns the text and indices to remove.
    /// The caller (Agent) calls the LLM and then replaces messages.
    pub fn prepare_summary_compact(
        &self,
        messages: &[Message],
        num_turns_to_summarize: usize,
    ) -> Option<SummarizeRequest> {
        if num_turns_to_summarize == 0 || messages.is_empty() {
            return None;
        }

        // Find the split point: each real User message starts a new turn.
        let turn_boundaries: Vec<usize> = messages
            .iter()
            .enumerate()
            .filter_map(|(i, msg)| is_real_user_message(msg).then_some(i))
            .collect();

        if turn_boundaries.len() <= num_turns_to_summarize {
            return None; // not enough turns
        }

        let split_idx = turn_boundaries[num_turns_to_summarize];
        let turns_text = format_messages_for_summary(&messages[..split_idx]);
        let prompt = TurnSummary::prompt_for_llm(&turns_text);

        Some(SummarizeRequest {
            turns_text,
            turns_to_remove: num_turns_to_summarize,
            split_index: split_idx,
            prompt,
        })
    }

    /// Budget-based LLM summary preparation that works for BOTH multi-turn
    /// conversations (selecting oldest real user turns) and single-user-turn
    /// ReAct episodes (preserving `messages[0]` and selecting oldest atomic
    /// tool groups) covering roughly `target_fraction` of conversation tokens.
    pub fn prepare_summary_by_budget(
        &self,
        messages: &[Message],
        target_fraction: f64,
        msg_tokens: impl Fn(&Message) -> usize,
    ) -> Option<SummarizeRequest> {
        self.prepare_summary_by_budget_with_focus(messages, target_fraction, None, msg_tokens)
    }

    /// Like [`Self::prepare_summary_by_budget`], with optional user preservation focus.
    pub fn prepare_summary_by_budget_with_focus(
        &self,
        messages: &[Message],
        target_fraction: f64,
        focus: Option<&str>,
        msg_tokens: impl Fn(&Message) -> usize,
    ) -> Option<SummarizeRequest> {
        if messages.is_empty() {
            return None;
        }

        let real_user_indices: Vec<usize> = messages
            .iter()
            .enumerate()
            .filter_map(|(i, m)| is_real_user_message(m).then_some(i))
            .collect();

        let total_tokens: usize = messages.iter().map(&msg_tokens).sum();
        let target_tokens =
            ((total_tokens as f64) * target_fraction.clamp(0.1, 0.8)).ceil().max(1.0) as usize;

        if real_user_indices.len() >= 2 {
            // Multi-turn mode: summarize oldest real user turns covering target_tokens,
            // always keeping at least the latest real user turn untouched.
            let mut prefix_tokens = vec![0usize; messages.len() + 1];
            for (i, msg) in messages.iter().enumerate() {
                prefix_tokens[i + 1] = prefix_tokens[i] + msg_tokens(msg);
            }

            let mut chosen_turn_count = real_user_indices.len() - 1;
            for (k, &split_idx) in real_user_indices.iter().enumerate().skip(1) {
                if prefix_tokens[split_idx] >= target_tokens {
                    chosen_turn_count = k;
                    break;
                }
            }
            let split_idx = real_user_indices[chosen_turn_count];
            let turns_text = format_messages_for_summary(&messages[..split_idx]);
            let prompt = TurnSummary::prompt_for_llm_with_focus(&turns_text, focus);
            return Some(SummarizeRequest {
                turns_text,
                turns_to_remove: chosen_turn_count,
                split_index: split_idx,
                prompt,
            });
        }

        if real_user_indices.len() == 1 {
            // Single-user-turn ReAct mode: preserve the real user task prompt and
            // summarize older atomic tool groups covering ~target_tokens.
            let user_idx = real_user_indices[0];
            let body_start = if user_idx == 0 {
                summary_prefix_end(messages).max(1)
            } else {
                user_idx + 1
            };
            if body_start >= messages.len() {
                return None;
            }
            let groups = partition_atomic_groups(&messages[body_start..]);
            if groups.len() <= 1 {
                return None;
            }
            let preferred_keep = self.gradient_keep_recent.max(1);
            let keep_groups = if groups.len() > preferred_keep {
                preferred_keep
            } else {
                1
            };
            let max_end_group = groups.len() - keep_groups;
            if max_end_group == 0 {
                return None;
            }

            let mut cumulative = 0usize;
            let mut chosen_groups = max_end_group;
            for (idx, group) in groups.iter().enumerate().take(max_end_group) {
                let group_tokens: usize = messages[(body_start + group.start)..(body_start + group.end)]
                    .iter()
                    .map(&msg_tokens)
                    .sum();
                cumulative += group_tokens;
                if cumulative >= target_tokens {
                    chosen_groups = idx + 1;
                    break;
                }
            }
            let split_idx = body_start + groups[chosen_groups - 1].end;
            let mut turns_text = format!(
                "\n--- Original Task (User) ---\n{}\n",
                truncate_preview(messages[user_idx].content.as_deref().unwrap_or(""), 2_400)
            );
            turns_text.push_str(&format_messages_for_summary(
                &messages[body_start..split_idx],
            ));
            let turns_text = cap_summary_input(&turns_text);
            let prompt = TurnSummary::prompt_for_llm_with_focus(&turns_text, focus);
            return Some(SummarizeRequest {
                turns_text,
                turns_to_remove: chosen_groups,
                split_index: split_idx,
                prompt,
            });
        }

        None
    }

    /// Apply a summary delta returned by the LLM, merging into any existing
    /// RollingSummary at the front of the window (PLAN-0016).
    /// Historical thinking is stripped without touching the retained active turn.
    pub fn apply_summary(
        messages: &mut Vec<Message>,
        split_idx: usize,
        summary: &TurnSummary,
        _num_turns: usize,
    ) -> String {
        Self::apply_summary_with_ledger(messages, split_idx, summary, None)
    }

    /// Like [`apply_summary`], merging an optional file ledger into the files block.
    ///
    /// Never inserts a bare `Role::Assistant` `[RollingSummary]` at index 0:
    /// - Single-user-turn mode preserves `messages[0]` (the real User task) and places
    ///   `Assistant(COMPACT_STEPS_ACK)` + `User(RollingSummary)` right after it.
    /// - Multi-user-turn mode places `User(RollingSummary)` at index 0 (and inserts
    ///   `Assistant(COMPACT_TURNS_ACK)` if the next message is `Role::User`).
    pub fn apply_summary_with_ledger(
        messages: &mut Vec<Message>,
        split_idx: usize,
        delta: &TurnSummary,
        ledger: Option<&crate::runtime::FileLedger>,
    ) -> String {
        let prior = find_rolling_summary(messages).unwrap_or_default();
        let merged = merge_summary(&prior, delta, ledger);
        let summary_text = merged.to_message_content();

        let real_users: Vec<usize> = messages
            .iter()
            .enumerate()
            .filter_map(|(i, m)| is_real_user_message(m).then_some(i))
            .collect();

        let safe_split = split_idx.min(messages.len());
        if real_users.len() == 1 {
            let user_idx = real_users[0];
            let user_msg = messages[user_idx].clone();
            let suffix_start = safe_split.max(user_idx + 1);
            let mut kept: Vec<Message> = messages[suffix_start..]
                .iter()
                .skip_while(|m| {
                    is_rolling_summary_message(m)
                        || is_compact_ack_message(m)
                        || m.role == crate::types::Role::Tool
                })
                .cloned()
                .collect();
            messages.clear();
            messages.push(user_msg);
            messages.push(Message::assistant(COMPACT_STEPS_ACK));
            messages.push(Message::user(&summary_text));
            messages.append(&mut kept);
        } else {
            messages.drain(..safe_split);
            while messages.first().is_some_and(|m| {
                is_rolling_summary_message(m)
                    || is_compact_ack_message(m)
                    || m.role == crate::types::Role::Tool
            }) {
                messages.remove(0);
            }
            messages.insert(0, Message::user(&summary_text));
            if messages
                .get(1)
                .is_some_and(|m| m.role == crate::types::Role::User)
            {
                messages.insert(1, Message::assistant(COMPACT_TURNS_ACK));
            }
        }

        crate::hygiene::strip_historical_thinking(messages);
        summary_text
    }

    /// Ensure a RollingSummary exists and merge `ledger` into it
    /// without dropping conversation turns (used before chunked_drop).
    pub fn upsert_ledger_into_rolling_summary(
        messages: &mut Vec<Message>,
        ledger: &crate::runtime::FileLedger,
    ) -> String {
        let prior = find_rolling_summary(messages).unwrap_or_default();
        let merged = merge_summary(&prior, &TurnSummary::default(), Some(ledger));
        let text = merged.to_message_content();

        if let Some(idx) = find_rolling_summary_index(messages) {
            if idx == 0 {
                messages[0] = Message::user(&text);
                if messages
                    .get(1)
                    .is_some_and(|m| m.role == crate::types::Role::User)
                {
                    messages.insert(1, Message::assistant(COMPACT_TURNS_ACK));
                }
            } else if idx == 1 && messages[0].role == crate::types::Role::User {
                messages[1] = Message::assistant(COMPACT_STEPS_ACK);
                messages.insert(2, Message::user(&text));
            } else {
                messages[idx] = Message::user(&text);
            }
            return text;
        }

        let real_users: Vec<usize> = messages
            .iter()
            .enumerate()
            .filter_map(|(i, m)| is_real_user_message(m).then_some(i))
            .collect();

        if messages.is_empty() {
            messages.push(Message::user(&text));
        } else if real_users.len() == 1 && messages[0].role == crate::types::Role::User {
            messages.insert(1, Message::assistant(COMPACT_STEPS_ACK));
            messages.insert(2, Message::user(&text));
        } else if messages[0].role == crate::types::Role::User {
            messages.insert(0, Message::user(&text));
            messages.insert(1, Message::assistant(COMPACT_TURNS_ACK));
        } else {
            messages.insert(0, Message::user(&text));
        }
        text
    }

    // ── Stage 1-3 pipeline ──────────────────────────────────────────

    /// Run Stage 1-3 (snip, dedup, chunk) in order. These are purely
    /// deterministic — no LLM required. Stage 4 (LLM summary) is handled
    /// externally by the caller via `prepare_summary_compact` / `apply_summary`.
    ///
    /// Returns a CompressionResult with stats.
    pub fn run_stages_1_3(
        &mut self,
        messages: &mut Vec<Message>,
        token_counter: impl Fn(&[Message]) -> usize,
    ) -> CompressionResult {
        let tokens_before = token_counter(messages);
        let msgs_before = messages.len();
        let mut stages = Vec::new();

        let snipped = self.snip_compact(messages);
        if snipped > 0 {
            stages.push("snipCompact");
        }

        let deduped = self.dedup_compact(messages);
        if deduped > 0 {
            stages.push("dedupCompact");
        }

        let chunked = self.chunk_compact(messages);
        if chunked > 0 {
            stages.push("chunkCompact");
        }

        CompressionResult {
            stages_ran: stages,
            tokens_before,
            tokens_after: token_counter(messages),
            messages_before: msgs_before,
            messages_after: messages.len(),
        }
    }

    /// Run the full pipeline (stages 1-3 + gradient). Stages 4-5 require LLM.
    pub fn run_pipeline(
        &mut self,
        messages: &mut Vec<Message>,
        token_counter: impl Fn(&[Message]) -> usize,
        max_tokens: usize,
    ) -> CompressionResult {
        let current = token_counter(messages);
        let threshold = (max_tokens as f64 * self.auto_compact_threshold) as usize;

        if current <= threshold {
            return CompressionResult {
                stages_ran: vec![],
                tokens_before: current,
                tokens_after: current,
                messages_before: messages.len(),
                messages_after: messages.len(),
            };
        }

        self.run_stages_1_3(messages, token_counter)
    }
}

// ── Helpers ──────────────────────────────────────────────────────────

fn truncate_preview(text: &str, max_chars: usize) -> String {
    if text.len() <= max_chars {
        return text.to_string();
    }
    let end = text.floor_char_boundary(max_chars);
    format!("{}...", &text[..end])
}

const SUMMARY_USER_MAX_CHARS: usize = 2_400;
const SUMMARY_ASSISTANT_MAX_CHARS: usize = 2_400;
const SUMMARY_INPUT_MAX_CHARS: usize = 40_000;

fn cap_summary_input(text: &str) -> String {
    if text.len() <= SUMMARY_INPUT_MAX_CHARS {
        return text.to_string();
    }
    let marker = "\n\n[... earlier transcript middle omitted for summarizer budget ...]\n\n";
    let budget = SUMMARY_INPUT_MAX_CHARS.saturating_sub(marker.len());
    let head_budget = budget / 2;
    let tail_budget = budget.saturating_sub(head_budget);
    let head_end = crate::util::floor_char_boundary(text, head_budget);
    let tail_target = text.len().saturating_sub(tail_budget);
    let tail_start = text
        .char_indices()
        .map(|(idx, _)| idx)
        .find(|idx| *idx >= tail_target)
        .unwrap_or(text.len());
    format!("{}{}{}", &text[..head_end], marker, &text[tail_start..])
}

fn format_messages_for_summary(messages: &[Message]) -> String {
    let mut turns_text = String::new();
    let mut turn_num = 0;
    for msg in messages {
        if is_compact_ack_message(msg) || is_rolling_summary_message(msg) {
            continue;
        }
        match msg.role {
            crate::types::Role::User => {
                turn_num += 1;
                let preview =
                    truncate_preview(msg.content.as_deref().unwrap_or(""), SUMMARY_USER_MAX_CHARS);
                turns_text.push_str(&format!("\n--- Turn {} (User) ---\n{}\n", turn_num, preview));
            }
            crate::types::Role::Assistant => {
                if let Some(ref content) = msg.content {
                    let visible = crate::hygiene::strip_thinking_in_content(content);
                    if !visible.is_empty() {
                        let preview = truncate_preview(&visible, SUMMARY_ASSISTANT_MAX_CHARS);
                        turns_text.push_str(&format!("[Assistant]: {}\n", preview));
                    }
                }
                if let Some(ref calls) = msg.tool_calls {
                    for call in calls {
                        turns_text.push_str(&format!("[Tool call: {}]\n", call.function.name));
                    }
                }
            }
            crate::types::Role::Tool => {
                let preview = msg
                    .content
                    .as_deref()
                    .map(|c| truncate_preview(c, 300))
                    .unwrap_or_default();
                let name = msg.name.as_deref().unwrap_or("unknown");
                turns_text.push_str(&format!("[Tool result: {}] {}\n", name, preview));
            }
            _ => {}
        }
    }
    cap_summary_input(&turns_text)
}

/// Request for LLM-based summarization.
#[derive(Debug, Clone)]
pub struct SummarizeRequest {
    /// Text representation of the turns to summarize.
    pub turns_text: String,
    /// Number of turns being summarized.
    pub turns_to_remove: usize,
    /// Index in the messages vec where to split.
    pub split_index: usize,
    /// Prompt to send to the LLM.
    pub prompt: String,
}

// ── Tests ────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{FunctionCall, Role, ToolCall};

    fn make_tool_call_msg(id: &str, name: &str, args: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: Some("Let me use a tool.".to_string()),
            tool_calls: Some(vec![ToolCall {
                id: id.to_string(),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: name.to_string(),
                    arguments: args.to_string(),
                },
            }]),
            tool_call_id: None,
            name: None,
            model: None,
            metadata: None,
            reasoning: None,
            images: None,
        }
    }

    fn make_tool_result(id: &str, name: &str, content: &str) -> Message {
        Message {
            role: Role::Tool,
            content: Some(content.to_string()),
            tool_calls: None,
            tool_call_id: Some(id.to_string()),
            name: Some(name.to_string()),
            model: None,
            metadata: None,
            reasoning: None,
            images: None,
        }
    }

    #[test]
    fn test_snip_compact_truncates_long_results() {
        let comp = Compressor::new();
        // Incidental tool (exec) over the dual budget → truncated.
        let oversized = "x".repeat(crate::hygiene::policy::INCIDENTAL_MAX_CHARS + 1024);
        let mut msgs = vec![make_tool_result("c1", "exec", &oversized)];
        let modified = comp.snip_compact(&mut msgs);
        assert_eq!(modified, 1);
        let content = msgs[0].content.as_ref().unwrap();
        assert!(content.len() < oversized.len());
        assert!(content.contains("truncated"));
    }

    #[test]
    fn test_snip_compact_skips_short_results() {
        let comp = Compressor::new();
        let mut msgs = vec![make_tool_result("c1", "exec", "short result")];
        let modified = comp.snip_compact(&mut msgs);
        assert_eq!(modified, 0);
    }

    #[test]
    fn test_dedup_compact_collapses_duplicates() {
        let comp = Compressor::new();
        let mut msgs = vec![
            make_tool_result("c1", "read_file", &"A".repeat(100)),
            make_tool_result("c2", "read_file", &"A".repeat(100)), // same!
            make_tool_result("c3", "read_file", &"B".repeat(100)), // different
        ];
        let deduped = comp.dedup_compact(&mut msgs);
        assert_eq!(deduped, 1);
        assert!(msgs[1].content.as_ref().unwrap().contains("Same as"));
        assert_eq!(msgs[2].content.as_deref().unwrap(), &"B".repeat(100));
    }

    #[test]
    fn test_dedup_compact_skips_short() {
        let comp = Compressor::new();
        let mut msgs = vec![
            make_tool_result("c1", "read_file", "hi"),
            make_tool_result("c2", "read_file", "hi"),
        ];
        let deduped = comp.dedup_compact(&mut msgs);
        assert_eq!(deduped, 0); // too short to dedup
    }

    #[test]
    fn test_chunk_compact_merges_pairs() {
        let comp = Compressor::new();
        let mut msgs = vec![
            make_tool_call_msg("c1", "read_file", r#"{"path":"main.rs"}"#),
            make_tool_result("c1", "read_file", "fn main() {}"),
            // padding so protect_recent (8) doesn't cover the pair above
            Message::user("padding 1"),
            Message::assistant("padding 2"),
            Message::user("padding 3"),
            Message::assistant("padding 4"),
            Message::user("padding 5"),
            Message::assistant("padding 6"),
            Message::user("padding 7"),
            Message::assistant("padding 8"),
        ];
        let merged = comp.chunk_compact(&mut msgs);
        assert_eq!(merged, 1);
        assert_eq!(msgs[0].role, crate::types::Role::Assistant);
        let content = msgs[0].content.as_ref().unwrap();
        assert!(content.contains("read_file"));
        assert!(content.contains("fn main()"));
    }

    #[test]
    fn test_chunk_compact_skips_non_matching_ids() {
        let comp = Compressor::new();
        let mut msgs = vec![
            make_tool_call_msg("c1", "read_file", r#"{"path":"a.rs"}"#),
            make_tool_result("c2", "read_file", "content"), // different id
        ];
        let merged = comp.chunk_compact(&mut msgs);
        assert_eq!(merged, 0);
        assert_eq!(msgs.len(), 2);
    }

    #[test]
    fn active_react_turn_is_never_compacted() {
        let mut comp = Compressor::default();
        let mut msgs = vec![Message::user("single long task")];
        for i in 0..6 {
            let id = format!("active_{i}");
            msgs.push(make_tool_call_msg(&id, "exec", "{}"));
            msgs.push(make_tool_result(
                &id,
                "exec",
                &format!("unique-{i}-{}", "x".repeat(20_000)),
            ));
        }
        let result = comp.run_stages_1_3(&mut msgs, |messages| messages.len());

        assert!(result.stages_ran.is_empty());
        assert_eq!(msgs.len(), 13);
        for i in 0..6 {
            assert_eq!(
                msgs[1 + i * 2].tool_calls.as_ref().unwrap()[0].id,
                format!("active_{i}")
            );
            assert!(
                msgs[2 + i * 2]
                    .content
                    .as_ref()
                    .unwrap()
                    .contains(&format!("unique-{i}"))
            );
        }
    }

    #[test]
    fn test_prepare_summary_compact() {
        let comp = Compressor::new();
        let msgs = vec![
            Message::user("task 1"),
            Message::assistant("working on it"),
            make_tool_call_msg("c1", "read_file", "{}"),
            make_tool_result("c1", "read_file", "data"),
            Message::user("task 2"),
            Message::assistant("done"),
        ];

        let req = comp.prepare_summary_compact(&msgs, 1);
        assert!(req.is_some());
        let req = req.unwrap();
        assert!(req.prompt.contains("task 1"));
        assert!(req.prompt.contains("read_file"));
        assert_eq!(req.split_index, 4); // second User message starts at index 4
    }

    #[test]
    fn test_prepare_summary_compact_not_enough_turns() {
        let comp = Compressor::new();
        let msgs = vec![Message::user("hi"), Message::assistant("hello")];
        let req = comp.prepare_summary_compact(&msgs, 3);
        assert!(req.is_none());
    }

    #[test]
    fn test_apply_summary() {
        let active = Message::assistant("done2").with_reasoning(crate::types::ReasoningState {
            text: Some("active reasoning".into()),
            encrypted_content: Some("active blob".into()),
            signature: None,
            summary: None,
        });
        let mut msgs = vec![
            Message::user("task1"),
            Message::assistant("done1"),
            Message::user("task2"),
            active,
        ];

        let summary = TurnSummary {
            decisions: vec!["decided to refactor".to_string()],
            files: SummaryFiles {
                wrote: vec!["src/main.rs".to_string()],
                ..Default::default()
            },
            facts: vec!["codebase uses async".to_string()],
            ..Default::default()
        };

        let text = Compressor::apply_summary(&mut msgs, 2, &summary, 1);
        assert_eq!(msgs.len(), 4); // User(summary) + Assistant(ack) + User(task2) + done2
        assert_eq!(msgs[0].role, crate::types::Role::User);
        assert_eq!(msgs[1].role, crate::types::Role::Assistant);
        assert_eq!(msgs[2].role, crate::types::Role::User);
        assert!(is_valid_message_topology(&msgs));
        assert_eq!(
            msgs[3]
                .reasoning
                .as_ref()
                .and_then(|reasoning| reasoning.encrypted_content.as_deref()),
            Some("active blob")
        );
        assert!(
            msgs[0]
                .content
                .as_ref()
                .unwrap()
                .contains("decided to refactor")
        );
        assert!(text.contains(ROLLING_SUMMARY_PREFIX));
    }

    #[test]
    fn test_run_stages_1_3() {
        let mut comp = Compressor::default();

        let mut msgs = vec![
            Message::user("old task"),
            Message::assistant("working"),
            make_tool_call_msg("c1", "read_file", "{}"),
            // Incidental tool over the dual budget so snipCompact engages.
            make_tool_result(
                "c1",
                "exec",
                &"x".repeat(crate::hygiene::policy::INCIDENTAL_MAX_CHARS + 1024),
            ),
            Message::user("recent task"),
            Message::assistant("done"),
        ];

        let result = comp.run_stages_1_3(&mut msgs, |m| m.len() * 100);
        assert!(result.stages_ran.contains(&"snipCompact"));
    }

    #[test]
    fn test_compression_result_savings() {
        let result = CompressionResult {
            stages_ran: vec!["snipCompact", "chunkCompact"],
            tokens_before: 1000,
            tokens_after: 400,
            messages_before: 10,
            messages_after: 5,
        };
        assert!((result.savings_percent() - 60.0).abs() < 0.01);
        assert!(result.summary().contains("60%"));
    }

    #[test]
    fn test_turn_summary_to_context_string() {
        let summary = TurnSummary {
            decisions: vec!["use async/await".to_string()],
            files: SummaryFiles {
                wrote: vec!["main.rs".to_string(), "lib.rs".to_string()],
                ..Default::default()
            },
            errors_open: vec!["tokio runtime panic".to_string()],
            facts: vec!["Rust 2024 edition".to_string()],
            notes: vec!["need to test edge case".to_string()],
            ..Default::default()
        };

        let s = summary.to_context_string();
        assert!(s.contains("async/await"));
        assert!(s.contains("main.rs, lib.rs"));
        assert!(s.contains("tokio runtime"));
        assert!(s.contains("edge case"));
        assert!(s.contains("Rust 2024"));
    }

    #[test]
    fn test_prompt_for_llm() {
        let prompt = TurnSummary::prompt_for_llm("User: hello\nAssistant: hi");
        assert!(prompt.contains("decisions"));
        assert!(prompt.contains("hello"));
        assert!(prompt.contains("JSON"));
        assert!(prompt.contains("Do NOT invent Done/In Progress"));
    }

    #[test]
    fn rolling_summary_round_trips_structured_fields() {
        let original = TurnSummary {
            goal: Some("ship compact fixes".into()),
            decisions: vec!["prefer chunked_drop".into(), "clamp max_output".into()],
            files: SummaryFiles {
                read: vec!["a.rs".into(), "b.rs".into()],
                wrote: vec!["compact.rs".into()],
                deleted: vec!["tmp.log".into()],
            },
            errors_open: vec!["flaky test".into()],
            facts: vec!["threshold uses usable budget".into()],
            notes: vec!["keep summary parse honest".into()],
        };
        let rendered = original.to_message_content();
        let parsed = TurnSummary::parse_from_message(&rendered).expect("parse");
        assert_eq!(parsed, original);
    }

    #[test]
    fn upsert_after_parse_keeps_prior_files_when_ledger_emptyish() {
        // Simulate restore: only the rendered message exists; re-parse then
        // merge a new ledger write without wiping prior structured files.
        let prior = TurnSummary {
            files: SummaryFiles {
                wrote: vec!["old.rs".into()],
                read: vec!["docs.md".into()],
                ..Default::default()
            },
            decisions: vec!["keep dual-track".into()],
            ..Default::default()
        };
        let content = prior.to_message_content();
        let mut messages = vec![Message::assistant(&content)];
        let mut ledger = crate::runtime::FileLedger::new();
        ledger.record_wrote("new.rs");
        Compressor::upsert_ledger_into_rolling_summary(&mut messages, &ledger);
        let merged =
            TurnSummary::parse_from_message(messages[0].content.as_deref().expect("content"))
                .expect("parse");
        assert!(merged.files.wrote.iter().any(|p| p == "old.rs"));
        assert!(merged.files.wrote.iter().any(|p| p == "new.rs"));
        assert!(merged.files.read.iter().any(|p| p == "docs.md"));
        assert!(merged.decisions.iter().any(|d| d == "keep dual-track"));
    }

    #[test]
    fn test_merge_summary_caps_and_wrote_over_read() {
        let old = TurnSummary {
            decisions: vec!["a".into()],
            files: SummaryFiles {
                read: vec!["a.rs".into()],
                ..Default::default()
            },
            facts: (0..10).map(|i| format!("f{i}")).collect(),
            ..Default::default()
        };
        let delta = TurnSummary {
            decisions: vec!["b".into()],
            files: SummaryFiles {
                wrote: vec!["a.rs".into()],
                ..Default::default()
            },
            facts: vec!["new".into()],
            ..Default::default()
        };
        let mut ledger = crate::runtime::FileLedger::new();
        ledger.record_read("b.rs");
        ledger.record_wrote("c.rs");

        let merged = merge_summary(&old, &delta, Some(&ledger));
        assert!(merged.decisions.contains(&"a".into()));
        assert!(merged.decisions.contains(&"b".into()));
        assert!(!merged.files.read.iter().any(|p| p == "a.rs"));
        assert!(merged.files.wrote.iter().any(|p| p == "a.rs"));
        assert!(merged.files.wrote.iter().any(|p| p == "c.rs"));
        assert!(merged.files.read.iter().any(|p| p == "b.rs"));
        assert!(merged.facts.len() <= MAX_FACTS);
    }

    #[test]
    fn test_merge_summary_bounded_across_three_merges() {
        let mut s = TurnSummary::default();
        for i in 0..3 {
            let delta = TurnSummary {
                decisions: vec![format!("d{i}")],
                facts: (0..5).map(|j| format!("f{i}-{j}")).collect(),
                ..Default::default()
            };
            s = merge_summary(&s, &delta, None);
        }
        assert!(s.decisions.len() <= MAX_DECISIONS);
        assert!(s.facts.len() <= MAX_FACTS);
        assert!(s.decisions.contains(&"d2".into()));
    }

    #[test]
    fn partition_atomic_groups_keeps_parallel_tool_calls_together() {
        let mut assistant = make_tool_call_msg("c1", "read_file", "{}");
        assistant.tool_calls.as_mut().unwrap().push(ToolCall {
            id: "c2".into(),
            call_type: "function".into(),
            function: FunctionCall {
                name: "grep".into(),
                arguments: "{}".into(),
            },
        });
        let msgs = vec![
            Message::user("task"),
            assistant,
            make_tool_result("c1", "read_file", "a"),
            make_tool_result("c2", "grep", "b"),
            Message::assistant("done"),
        ];
        let groups = partition_atomic_groups(&msgs);
        assert_eq!(groups, vec![0..1, 1..4, 4..5]);
        assert!(is_valid_message_topology(&msgs));
    }

    #[test]
    fn is_valid_message_topology_rejects_invalid_sequences() {
        assert!(is_valid_message_topology(&[]));
        assert!(!is_valid_message_topology(&[Message::assistant("summary")]));
        assert!(!is_valid_message_topology(&[
            Message::user("hi"),
            make_tool_result("c1", "exec", "orphan"),
        ]));
        assert!(!is_valid_message_topology(&[
            Message::user("hi"),
            make_tool_call_msg("c1", "exec", "{}"),
            Message::user("interrupted before tool result"),
        ]));
        assert!(!is_valid_message_topology(&[
            Message::user("hi"),
            make_tool_call_msg("c1", "exec", "{}"),
            make_tool_result("wrong_id", "exec", "mismatch"),
        ]));
    }

    #[test]
    fn single_turn_react_snip_and_dedup_compact_older_steps_only() {
        let comp = Compressor::default();
        let mut msgs = vec![Message::user("single 12-step task")];
        let dup_body = "identical read output ".repeat(5);
        let big_body = "x".repeat(crate::hygiene::policy::INCIDENTAL_MAX_CHARS + 500);
        for i in 0..12 {
            let id = format!("call_{i}");
            msgs.push(make_tool_call_msg(&id, "exec", "{}"));
            let body = if i == 0 {
                big_body.clone()
            } else if i < 4 {
                dup_body.clone()
            } else {
                format!("step-{i}-unique")
            };
            msgs.push(make_tool_result(&id, "exec", &body));
        }

        let snipped = comp.snip_compact(&mut msgs);
        let deduped = comp.dedup_compact(&mut msgs);
        assert_eq!(snipped, 1);
        assert_eq!(deduped, 2); // call_2 and call_3 deduped against call_1
        // Most recent 6 atomic groups (call_6..call_11) untouched
        for i in 6..12 {
            assert_eq!(
                msgs[1 + i * 2 + 1].content.as_deref(),
                Some(format!("step-{i}-unique").as_str())
            );
        }
        assert!(is_valid_message_topology(&msgs));
    }

    #[test]
    fn prepare_summary_by_budget_works_on_multi_turn_tool_heavy_and_single_turn_react() {
        let comp = Compressor::default();

        // Regression: 3 User turns + 30 tool messages (36 total msgs).
        // Old num_turns = 36 * 2 / 5 = 14 > 3 returned None!
        let mut multi = Vec::new();
        for u in 0..3 {
            multi.push(Message::user(&format!("turn {u}")));
            for s in 0..5 {
                let id = format!("u{u}_s{s}");
                multi.push(make_tool_call_msg(&id, "read_file", "{}"));
                multi.push(make_tool_result(&id, "read_file", &"z".repeat(400)));
            }
        }
        let multi_req = comp
            .prepare_summary_by_budget(&multi, 0.45, |m| {
                m.content.as_ref().map_or(10, |c| c.len() / 4 + 10)
            })
            .expect("multi-turn tool-heavy must summarize");
        assert!(multi_req.split_index < multi.len());
        assert_eq!(multi[multi_req.split_index].role, Role::User);

        // Single-turn 20-step ReAct: preserves original User task and summarizes older groups.
        let mut single = vec![Message::user("original single task")];
        for i in 0..20 {
            let id = format!("s_{i}");
            single.push(make_tool_call_msg(&id, "exec", "{}"));
            single.push(make_tool_result(&id, "exec", &"y".repeat(400)));
        }
        let single_req = comp
            .prepare_summary_by_budget(&single, 0.45, |m| {
                m.content.as_ref().map_or(10, |c| c.len() / 4 + 10)
            })
            .expect("single-turn tool-heavy must summarize");
        assert!(single_req.split_index > 1);
        assert!(single_req.turns_text.contains("original single task"));

        let delta = TurnSummary {
            decisions: vec!["use atomic groups".into()],
            ..Default::default()
        };
        Compressor::apply_summary_with_ledger(&mut single, single_req.split_index, &delta, None);
        assert_eq!(single[0].role, Role::User);
        assert_eq!(single[0].content.as_deref(), Some("original single task"));
        assert_eq!(single[1].role, Role::Assistant);
        assert_eq!(single[1].content.as_deref(), Some(COMPACT_STEPS_ACK));
        assert_eq!(single[2].role, Role::User);
        assert!(single[2].content.as_deref().unwrap().contains(ROLLING_SUMMARY_PREFIX));
        assert!(is_valid_message_topology(&single));

        // Second compaction on the already-compacted single-turn window still preserves [0]!
        for i in 20..35 {
            let id = format!("s_{i}");
            single.push(make_tool_call_msg(&id, "exec", "{}"));
            single.push(make_tool_result(&id, "exec", &"w".repeat(400)));
        }
        let second_req = comp
            .prepare_summary_by_budget(&single, 0.45, |m| {
                m.content.as_ref().map_or(10, |c| c.len() / 4 + 10)
            })
            .expect("second single-turn summary must succeed");
        let delta2 = TurnSummary {
            facts: vec!["second wave".into()],
            ..Default::default()
        };
        Compressor::apply_summary_with_ledger(&mut single, second_req.split_index, &delta2, None);
        assert_eq!(single[0].content.as_deref(), Some("original single task"));
        assert!(find_rolling_summary(&single).unwrap().decisions.contains(&"use atomic groups".to_string()));
        assert!(find_rolling_summary(&single).unwrap().facts.contains(&"second wave".to_string()));
        assert!(is_valid_message_topology(&single));
    }
}
