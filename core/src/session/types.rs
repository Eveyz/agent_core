use super::snapshot::IncrementalTranscriptHasher;
use crate::types::Message;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

// ── Types ────────────────────────────────────────────────────────────

/// Metadata for a saved session (no messages).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub start_time: String,
    pub end_time: Option<String>,
    pub message_count: u32,
    pub prompt_count: u32,
    pub cwd: String,
    pub model_used: String,
    pub tags: Vec<String>,
    pub archived: bool,
    pub parent_session_id: Option<String>,
    pub session_type: String,
    pub process_time_ms: u64,
    pub thought_time_ms: u64,
    pub mode: String,
    /// Session-scoped pinned goal (empty string in DB → None here).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_goal: Option<String>,
    #[serde(default)]
    pub goal_completed: bool,
    /// Sidebar pin (distinct from pinned_goal).
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub pinned_at: String,
    /// Explicitly requested active skills persisted across session restarts.
    #[serde(default)]
    pub active_skills: Vec<String>,
    /// Execution workspace mode: `"direct"` (project root) or `"isolated"` (worktree / CoW).
    #[serde(default)]
    pub workspace_mode: String,
    /// Underlying isolation mechanism: `"none"`, `"git_worktree"`, or `"cow_clone"`.
    #[serde(default)]
    pub isolation_kind: String,
    /// Local git branch backing an isolated git worktree session, if any.
    #[serde(default)]
    pub worktree_branch: String,
    /// Base commit SHA when the isolated git worktree was created, if any.
    #[serde(default)]
    pub base_commit: String,
    /// Original project root path for an isolated session (target for Apply Back).
    #[serde(default)]
    pub source_project_path: String,
    pub created_at: String,
    pub updated_at: String,
}

/// A first-class artifact tracked for a chat session (planning docs, walkthroughs,
/// media, reports, or files created under `~/.agverse/sessions/<sid>/artifacts/`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionArtifact {
    pub id: String,
    pub session_id: String,
    pub prompt_id: String,
    /// `"plan"` | `"walkthrough"` | `"task"` | `"media"` | `"document"` | `"file"`
    pub kind: String,
    pub name: String,
    /// Canonical/resolved absolute path on disk.
    pub path: String,
    /// User-friendly relative display path.
    pub relative_path: String,
    pub source_tool: String,
    pub size_bytes: u64,
    pub created_at: String,
    pub updated_at: String,
}

/// Classify an artifact's semantic kind from its filename / extension.
pub fn classify_artifact_kind(path: &std::path::Path) -> &'static str {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if name == "plan.md" || name == "implementation_plan.md" {
        return "plan";
    }
    if name == "walkthrough.md" {
        return "walkthrough";
    }
    if name == "task.md" {
        return "task";
    }
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" => "media",
        "md" | "markdown" | "txt" | "html" | "pdf" | "docx" | "pptx" | "csv" | "json" => "document",
        _ => "file",
    }
}

/// Decide whether a file written/edited by a tool should be indexed in
/// `session_artifacts`. Tracks planning docs, media files, and anything written
/// under `~/.agverse/sessions/<session_id>/`.
pub fn is_trackable_session_artifact(
    raw_path: &str,
    resolved: &std::path::Path,
    session_id: &str,
) -> bool {
    if crate::paths::is_planning_artifact_filename(raw_path) {
        return true;
    }
    let name_lower = resolved
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(
        name_lower.as_str(),
        "plan.md" | "implementation_plan.md" | "walkthrough.md" | "task.md"
    ) {
        return true;
    }
    if matches!(
        resolved
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif"
    ) {
        return true;
    }
    let session_root = crate::paths::session_dir(session_id);
    if resolved.starts_with(&session_root) {
        return true;
    }
    if let (Ok(canon_res), Ok(canon_root)) = (
        std::fs::canonicalize(resolved),
        std::fs::canonicalize(&session_root),
    ) && canon_res.starts_with(&canon_root)
    {
        return true;
    }
    false
}

/// A single prompt (user question + assistant's complete response cycle)
/// within a session. Maps directly to a "turn".
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Prompt {
    pub id: String,
    pub session_id: String,
    pub turn_index: u32,
    pub model: String,
    pub status: String,
    pub token_usage: serde_json::Value,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub created_at: String,
    pub messages: Vec<Message>,
}

impl SessionMeta {
    /// Format as a single-line summary for `/sessions` listing.
    pub fn display_line(&self) -> String {
        let archived = if self.archived { "[archived] " } else { "" };
        let sub = if self.session_type == "subagent" {
            "[sub] "
        } else {
            ""
        };
        let time: String = self.start_time.chars().take(16).collect();
        let short_id: String = self.id.chars().take(8).collect();
        format!(
            "{}{}{} | {} msgs | {} | {} | {}",
            archived, sub, short_id, self.message_count, time, self.title, self.cwd
        )
    }
}

/// A full session with all messages and prompts loaded.
#[derive(Debug, Clone)]
pub struct Session {
    pub meta: SessionMeta,
    pub messages: Vec<Message>,
    pub prompts: Vec<Prompt>,
}

/// Lightweight prompt summary for Overview / TOC / pagination without loading
/// megabytes of historical tool results and assistant bodies.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptHeader {
    pub id: String,
    pub session_id: String,
    pub turn_index: u32,
    pub model: String,
    pub status: String,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub created_at: String,
    /// First ~120 chars of the opening user message for display labels.
    pub user_preview: String,
}

/// Keyset-paginated session slice for fast UI resume (`O(page)` SQLite reads,
/// IPC payload, and JS heap instead of transferring the full conversation).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionPage {
    pub meta: SessionMeta,
    /// Prompts in this page (`turn_index ASC`), with messages ready for UI display.
    pub prompts: Vec<Prompt>,
    /// Total persisted prompts in this session.
    pub total_prompts: u32,
    /// Whether older prompts exist before `oldest_turn_index`.
    pub has_more: bool,
    /// Lowest `turn_index` in `prompts` (cursor for fetching the next older page).
    pub oldest_turn_index: Option<u32>,
    /// Lightweight headers for all prompts (sent on initial tail load so
    /// Overview / Plans / Subagents stay complete without full messages).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompt_headers: Vec<PromptHeader>,
}

/// Zero-copy active-session transcript loaded behind `Arc<Message>` together
/// with its precomputed rolling SHA-256 hasher. Shared between `SessionManager`'s
/// bounded hot-session LRU cache, `send_message`, `RunManager`, and `Run` so
/// consecutive turns avoid full SQLite reloads, deep `Message` cloning, and
/// full-transcript SHA-256 re-hashing.
#[derive(Clone)]
pub struct LoadedSessionTranscript {
    pub meta: SessionMeta,
    pub messages: Vec<Arc<Message>>,
    pub(crate) hasher: IncrementalTranscriptHasher,
}

impl LoadedSessionTranscript {
    /// Hex SHA-256 digest matching `SessionManager::transcript_prefix_sha256`
    /// in O(1) without re-serializing historical messages.
    pub fn prefix_sha256(&self) -> String {
        self.hasher.finalize_hex()
    }
}

#[derive(Debug, Clone)]
pub struct SessionCounts {
    pub total: usize,
    pub active: usize,
    pub archived: usize,
}
