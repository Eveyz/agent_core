//! Session Manager — persist and restore conversation sessions.
//!
//! Sessions are full conversation snapshots saved to SQLite.
//! Unlike Memory (which extracts knowledge), Sessions preserve the raw
//! message history so users can `/resume` exactly where they left off.
//!
//! ```text
//! Session = "what I was doing" (full message history, resumable)
//! Memory  = "what I know"     (extracted facts, searchable, cross-session)
//! ```

use crate::types::{ImageAttachment, Message, ReasoningState};
use anyhow::Result;
use chrono::Utc;
use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Weak};

const REASONING_METADATA_KEY: &str = "_reasoning";
const IMAGES_METADATA_KEY: &str = "_images";

/// Embed structured reasoning into the session `metadata` JSON blob so it
/// survives SQLite round-trips without a schema migration.
fn merge_reasoning_into_metadata(
    metadata: Option<&serde_json::Value>,
    reasoning: Option<&ReasoningState>,
) -> Option<serde_json::Value> {
    match (metadata, reasoning) {
        (None, None) => None,
        (Some(meta), None) => Some(meta.clone()),
        (None, Some(r)) if r.is_empty() => None,
        (None, Some(r)) => Some(serde_json::json!({ REASONING_METADATA_KEY: r })),
        (Some(meta), Some(r)) if r.is_empty() => Some(meta.clone()),
        (Some(meta), Some(r)) => {
            let mut obj = match meta {
                serde_json::Value::Object(map) => map.clone(),
                other => {
                    let mut map = serde_json::Map::new();
                    map.insert("_value".into(), other.clone());
                    map
                }
            };
            if let Ok(v) = serde_json::to_value(r) {
                obj.insert(REASONING_METADATA_KEY.into(), v);
            }
            Some(serde_json::Value::Object(obj))
        }
    }
}

/// Embed image attachment refs into metadata for SQLite persistence.
fn merge_images_into_metadata(
    metadata: Option<&serde_json::Value>,
    images: Option<&Vec<ImageAttachment>>,
) -> Option<serde_json::Value> {
    match (metadata, images) {
        (None, None) => None,
        (Some(meta), None) => Some(meta.clone()),
        (None, Some(imgs)) if imgs.is_empty() => None,
        (None, Some(imgs)) => Some(serde_json::json!({ IMAGES_METADATA_KEY: imgs })),
        (Some(meta), Some(imgs)) if imgs.is_empty() => Some(meta.clone()),
        (Some(meta), Some(imgs)) => {
            let mut obj = match meta {
                serde_json::Value::Object(map) => map.clone(),
                other => {
                    let mut map = serde_json::Map::new();
                    map.insert("_value".into(), other.clone());
                    map
                }
            };
            if let Ok(v) = serde_json::to_value(imgs) {
                obj.insert(IMAGES_METADATA_KEY.into(), v);
            }
            Some(serde_json::Value::Object(obj))
        }
    }
}

/// Pull `_reasoning` out of metadata on load; returns (cleaned_metadata, reasoning).
fn split_reasoning_from_metadata(
    metadata: Option<serde_json::Value>,
) -> (Option<serde_json::Value>, Option<ReasoningState>) {
    let Some(mut meta) = metadata else {
        return (None, None);
    };
    let reasoning = meta
        .as_object_mut()
        .and_then(|obj| obj.remove(REASONING_METADATA_KEY))
        .and_then(|v| serde_json::from_value::<ReasoningState>(v).ok())
        .filter(|r| !r.is_empty());
    let metadata = match &meta {
        serde_json::Value::Object(map) if map.is_empty() => None,
        serde_json::Value::Object(map) if map.len() == 1 && map.contains_key("_value") => {
            map.get("_value").cloned()
        }
        other => Some(other.clone()),
    };
    (metadata, reasoning)
}

/// Pull `_images` out of metadata on load; returns (cleaned_metadata, images).
fn split_images_from_metadata(
    metadata: Option<serde_json::Value>,
) -> (Option<serde_json::Value>, Option<Vec<ImageAttachment>>) {
    let Some(mut meta) = metadata else {
        return (None, None);
    };
    let images = meta
        .as_object_mut()
        .and_then(|obj| obj.remove(IMAGES_METADATA_KEY))
        .and_then(|v| serde_json::from_value::<Vec<ImageAttachment>>(v).ok())
        .filter(|imgs| !imgs.is_empty());
    let metadata = match &meta {
        serde_json::Value::Object(map) if map.is_empty() => None,
        serde_json::Value::Object(map) if map.len() == 1 && map.contains_key("_value") => {
            map.get("_value").cloned()
        }
        other => Some(other.clone()),
    };
    (metadata, images)
}

fn merge_ephemeral_into_metadata(message: &Message) -> Option<serde_json::Value> {
    let with_reasoning =
        merge_reasoning_into_metadata(message.metadata.as_ref(), message.reasoning.as_ref());
    merge_images_into_metadata(with_reasoning.as_ref(), message.images.as_ref())
}

fn split_ephemeral_from_metadata(
    metadata: Option<serde_json::Value>,
) -> (
    Option<serde_json::Value>,
    Option<ReasoningState>,
    Option<Vec<ImageAttachment>>,
) {
    let (metadata, reasoning) = split_reasoning_from_metadata(metadata);
    let (metadata, images) = split_images_from_metadata(metadata);
    (metadata, reasoning, images)
}

/// Borrowing serializer matching `messages_for_snapshot()` byte-for-byte without
/// cloning message contents or tool-call arrays.
#[derive(Serialize)]
struct SnapshotMessageRef<'a> {
    role: &'a crate::types::Role,
    content: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<&'a [crate::types::ToolCall]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    metadata: Option<std::borrow::Cow<'a, serde_json::Value>>,
}

impl<'a> SnapshotMessageRef<'a> {
    fn from_message(msg: &'a Message) -> Self {
        let has_reasoning = msg.reasoning.as_ref().is_some_and(|r| !r.is_empty());
        let has_images = msg.images.as_ref().is_some_and(|imgs| !imgs.is_empty());
        let metadata = if !has_reasoning && !has_images {
            msg.metadata.as_ref().map(std::borrow::Cow::Borrowed)
        } else {
            merge_ephemeral_into_metadata(msg).map(std::borrow::Cow::Owned)
        };
        Self {
            role: &msg.role,
            content: msg.content.as_deref().unwrap_or(""),
            tool_calls: msg.tool_calls.as_deref(),
            tool_call_id: msg.tool_call_id.as_deref(),
            name: msg.name.as_deref(),
            model: msg.model.as_deref(),
            metadata,
        }
    }
}

pub(crate) struct SnapshotMessagesRef<'a>(pub(crate) &'a [Message]);

impl Serialize for SnapshotMessagesRef<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.collect_seq(self.0.iter().map(SnapshotMessageRef::from_message))
    }
}

pub(crate) struct SnapshotArcMessagesRef<'a>(pub(crate) &'a [Arc<Message>]);

impl Serialize for SnapshotArcMessagesRef<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.collect_seq(
            self.0
                .iter()
                .map(|m| SnapshotMessageRef::from_message(m.as_ref())),
        )
    }
}

struct Sha256Writer<'a>(&'a mut Sha256);

impl std::io::Write for Sha256Writer<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Incremental SHA-256 hasher producing the exact byte-for-byte digest of
/// `serde_json::to_writer(..., &SnapshotMessagesRef(messages))` in O(1) per
/// appended message instead of re-serializing the entire transcript every turn.
#[derive(Clone)]
pub(crate) struct IncrementalTranscriptHasher {
    hasher: Sha256,
    count: usize,
}

impl Default for IncrementalTranscriptHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl IncrementalTranscriptHasher {
    pub(crate) fn new() -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"[");
        Self { hasher, count: 0 }
    }

    #[allow(dead_code)]
    pub(crate) fn from_messages(messages: &[Message]) -> Result<Self> {
        let mut s = Self::new();
        for msg in messages {
            s.push(msg)?;
        }
        Ok(s)
    }

    pub(crate) fn from_arc_messages(messages: &[Arc<Message>]) -> Result<Self> {
        let mut s = Self::new();
        for msg in messages {
            s.push(msg.as_ref())?;
        }
        Ok(s)
    }

    pub(crate) fn push(&mut self, msg: &Message) -> Result<()> {
        if self.count > 0 {
            self.hasher.update(b",");
        }
        let mut writer = Sha256Writer(&mut self.hasher);
        serde_json::to_writer(&mut writer, &SnapshotMessageRef::from_message(msg))?;
        self.count += 1;
        Ok(())
    }

    #[allow(dead_code)]
    pub(crate) fn count(&self) -> usize {
        self.count
    }

    /// Clone the small SHA-256 state, feed closing `]`, and return the hex digest in O(1).
    pub(crate) fn finalize_hex(&self) -> String {
        let mut finalized = self.hasher.clone();
        finalized.update(b"]");
        hex::encode(finalized.finalize())
    }
}

/// Stream crash-safe snapshot JSON directly into `writer` without cloning
/// message bodies or allocating an intermediate JSON string.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn write_snapshot_messages<W: std::io::Write>(
    writer: W,
    messages: &[Message],
) -> std::io::Result<()> {
    serde_json::to_writer(writer, &SnapshotMessagesRef(messages))
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))
}

/// Zero-copy `Arc<Message>` variant of [`write_snapshot_messages`].
pub(crate) fn write_snapshot_arc_messages<W: std::io::Write>(
    writer: W,
    messages: &[Arc<Message>],
) -> std::io::Result<()> {
    serde_json::to_writer(writer, &SnapshotArcMessagesRef(messages))
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))
}

/// Prepare messages for the crash-safe JSON snapshot. `Message::reasoning` is
/// omitted from normal provider serialization, so use the SQLite metadata
/// encoding here to preserve opaque blobs and signatures.
#[cfg(test)]
pub(crate) fn messages_for_snapshot(messages: &[Message]) -> Vec<Message> {
    messages
        .iter()
        .cloned()
        .map(|mut message| {
            message.metadata = merge_ephemeral_into_metadata(&message);
            message.reasoning = None;
            message.images = None;
            message
        })
        .collect()
}

fn messages_from_snapshot(messages: Vec<Message>) -> Vec<Message> {
    messages
        .into_iter()
        .map(|mut message| {
            let (metadata, reasoning, images) =
                split_ephemeral_from_metadata(message.metadata.take());
            message.metadata = metadata;
            message.reasoning = reasoning;
            message.images = images;
            message
        })
        .collect()
}

/// Remove only incomplete tool edges from an interrupted prompt. Complete
/// call/result pairs remain valuable execution context on resume.
fn sanitize_interrupted_history(messages: &mut Vec<Message>) {
    let result_ids: std::collections::HashSet<String> = messages
        .iter()
        .filter(|msg| msg.role == crate::types::Role::Tool)
        .filter_map(|msg| msg.tool_call_id.clone())
        .collect();

    let mut complete_call_ids = std::collections::HashSet::new();
    for msg in messages
        .iter_mut()
        .filter(|msg| msg.role == crate::types::Role::Assistant)
    {
        let Some(calls) = msg.tool_calls.as_mut() else {
            continue;
        };
        calls.retain(|call| result_ids.contains(&call.id));
        complete_call_ids.extend(calls.iter().map(|call| call.id.clone()));
        if calls.is_empty() {
            msg.tool_calls = None;
        }
    }

    messages.retain(|msg| {
        msg.role != crate::types::Role::Tool
            || msg
                .tool_call_id
                .as_ref()
                .is_some_and(|id| complete_call_ids.contains(id))
    });
}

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
        "md" | "markdown" | "txt" | "html" | "pdf" | "docx" | "pptx" | "csv" | "json" => {
            "document"
        }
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
    if let (Ok(canon_res), Ok(canon_root)) =
        (std::fs::canonicalize(resolved), std::fs::canonicalize(&session_root))
        && canon_res.starts_with(&canon_root)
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
        let time = &self.start_time[..self.start_time.len().min(16)];
        format!(
            "{}{}{} | {} msgs | {} | {} | {}",
            archived,
            sub,
            &self.id[..8],
            self.message_count,
            time,
            self.title,
            self.cwd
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

// ── Session Manager ──────────────────────────────────────────────────

pub const META_SELECT: &str = "SELECT id, title, summary, start_time, end_time, message_count, \
    COALESCE(prompt_count, 0), cwd, model_used, tags, \
    COALESCE(archived, 0), \
    COALESCE(parent_session_id, ''), COALESCE(session_type, 'main'), \
    COALESCE(process_time_ms, 0), COALESCE(thought_time_ms, 0), \
    COALESCE(mode, 'build'), \
    COALESCE(pinned_goal, ''), COALESCE(goal_completed, 0), \
    COALESCE(pinned, 0), COALESCE(pinned_at, ''), \
    COALESCE(active_skills, '[]'), \
    COALESCE(workspace_mode, 'direct'), COALESCE(isolation_kind, 'none'), \
    COALESCE(worktree_branch, ''), COALESCE(base_commit, ''), \
    COALESCE(source_project_path, ''), \
    created_at, updated_at FROM sessions";

pub fn row_to_meta(row: &rusqlite::Row) -> rusqlite::Result<SessionMeta> {
    let tags_str: String = row.get(9)?;
    let tags: Vec<String> = serde_json::from_str(&tags_str).unwrap_or_default();
    let parent: String = row.get(11)?;
    let stype: String = row.get(12)?;
    let pinned_goal: String = row.get(16)?;
    let active_skills_str: String = row.get(20)?;
    let active_skills: Vec<String> =
        serde_json::from_str(&active_skills_str).unwrap_or_default();
    Ok(SessionMeta {
        id: row.get(0)?,
        title: row.get(1)?,
        summary: row.get(2)?,
        start_time: row.get(3)?,
        end_time: row.get(4)?,
        message_count: row.get(5)?,
        prompt_count: row.get(6)?,
        cwd: row.get(7)?,
        model_used: row.get(8)?,
        tags,
        archived: row.get::<_, i32>(10)? != 0,
        parent_session_id: if parent.is_empty() {
            None
        } else {
            Some(parent)
        },
        session_type: stype,
        process_time_ms: row.get::<_, i64>(13)? as u64,
        thought_time_ms: row.get::<_, i64>(14)? as u64,
        mode: row.get(15)?,
        pinned_goal: if pinned_goal.is_empty() {
            None
        } else {
            Some(pinned_goal)
        },
        goal_completed: row.get::<_, i32>(17)? != 0,
        pinned: row.get::<_, i32>(18)? != 0,
        pinned_at: row.get(19)?,
        active_skills,
        workspace_mode: row.get(21)?,
        isolation_kind: row.get(22)?,
        worktree_branch: row.get(23)?,
        base_commit: row.get(24)?,
        source_project_path: row.get(25)?,
        created_at: row.get(26)?,
        updated_at: row.get(27)?,
    })
}

const MAX_CACHED_SESSION_PREFIXES: usize = 32;

struct CachedSessionRow {
    prompt_id: String,
    weak_arc: Option<Weak<Message>>,
    digest: [u8; 32],
}

impl CachedSessionRow {
    #[inline]
    fn same_live_arc(&self, ptr: Option<*const Message>) -> bool {
        match (&self.weak_arc, ptr) {
            (Some(weak), Some(p)) => weak.strong_count() > 0 && std::ptr::eq(weak.as_ptr(), p),
            _ => false,
        }
    }
}

struct CachedSessionPrefix {
    data_version: i64,
    db_max_row_id: i64,
    rows: Vec<CachedSessionRow>,
    last_used: u64,
}

#[derive(Default)]
struct SessionPrefixCache {
    entries: HashMap<String, CachedSessionPrefix>,
    tick: u64,
}

impl SessionPrefixCache {
    fn touch_get(&mut self, session_id: &str) -> Option<&CachedSessionPrefix> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let entry = self.entries.get_mut(session_id)?;
        entry.last_used = tick;
        Some(entry)
    }

    fn put(&mut self, session_id: String, mut entry: CachedSessionPrefix) {
        if self.entries.len() >= MAX_CACHED_SESSION_PREFIXES && !self.entries.contains_key(&session_id)
        {
            if let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest);
            }
        }
        self.tick = self.tick.wrapping_add(1);
        entry.last_used = self.tick;
        self.entries.insert(session_id, entry);
    }

    fn invalidate(&mut self, session_id: &str) {
        self.entries.remove(session_id);
    }
}

trait SessionMsgRef {
    fn as_message(&self) -> &Message;
    fn weak_arc(&self) -> Option<Weak<Message>> {
        None
    }
    fn arc_ptr(&self) -> Option<*const Message> {
        None
    }
}

impl SessionMsgRef for Message {
    #[inline]
    fn as_message(&self) -> &Message {
        self
    }
}

impl SessionMsgRef for Arc<Message> {
    #[inline]
    fn as_message(&self) -> &Message {
        self.as_ref()
    }

    #[inline]
    fn weak_arc(&self) -> Option<Weak<Message>> {
        Some(Arc::downgrade(self))
    }

    #[inline]
    fn arc_ptr(&self) -> Option<*const Message> {
        Some(Arc::as_ptr(self))
    }
}

#[inline]
fn hash_len_prefixed(hasher: &mut Sha256, s: &str) {
    hasher.update((s.len() as u64).to_le_bytes());
    hasher.update(s.as_bytes());
}

fn compute_row_digest_from_cols(
    prompt_id: &str,
    role: &str,
    content: &str,
    tool_calls_json: &str,
    tool_call_id: &str,
    name: &str,
    model: &str,
    metadata_json: &str,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hash_len_prefixed(&mut hasher, prompt_id);
    hash_len_prefixed(&mut hasher, role);
    hash_len_prefixed(&mut hasher, content);
    hasher.update(b"\x00TC:");
    hasher.update(tool_calls_json.as_bytes());
    hasher.update(b"\x00");
    hash_len_prefixed(&mut hasher, tool_call_id);
    hash_len_prefixed(&mut hasher, name);
    hash_len_prefixed(&mut hasher, model);
    hasher.update(b"\x00MD:");
    hasher.update(metadata_json.as_bytes());
    hasher.update(b"\x00");
    hasher.finalize().into()
}

fn compute_row_digest_from_msg(prompt_id: &str, msg: &Message) -> [u8; 32] {
    let mut hasher = Sha256::new();
    let role = msg.role.to_string();
    let content = msg.content.as_deref().unwrap_or("");
    let tool_call_id = msg.tool_call_id.as_deref().unwrap_or("");
    let name = msg.name.as_deref().unwrap_or("");
    let model = msg.model.as_deref().unwrap_or("");

    hash_len_prefixed(&mut hasher, prompt_id);
    hash_len_prefixed(&mut hasher, &role);
    hash_len_prefixed(&mut hasher, content);

    hasher.update(b"\x00TC:");
    if msg.tool_calls.is_none() {
        hasher.update(b"null");
    } else {
        let mut w = Sha256Writer(&mut hasher);
        if serde_json::to_writer(&mut w, &msg.tool_calls).is_err() {
            hasher.update(b"[]");
        }
    }
    hasher.update(b"\x00");

    hash_len_prefixed(&mut hasher, tool_call_id);
    hash_len_prefixed(&mut hasher, name);
    hash_len_prefixed(&mut hasher, model);

    hasher.update(b"\x00MD:");
    if msg.metadata.is_none()
        && msg.reasoning.as_ref().is_none_or(|r| r.is_empty())
        && msg.images.as_ref().is_none_or(|imgs| imgs.is_empty())
    {
        hasher.update(b"null");
    } else {
        let merged = merge_ephemeral_into_metadata(msg);
        let mut w = Sha256Writer(&mut hasher);
        if serde_json::to_writer(&mut w, &merged).is_err() {
            hasher.update(b"{}");
        }
    }
    hasher.update(b"\x00");
    hasher.finalize().into()
}

/// Manages session persistence in SQLite.
/// Uses the same Storage backend as the memory system.
pub struct SessionManager {
    storage: super::memory::storage::Storage,
    /// Bounded in-memory index of recently persisted `session_messages` prefixes
    /// (guarded by SQLite `PRAGMA data_version` + row count/max id), turning
    /// incremental append saves from O(N) full-table reads into O(delta) writes.
    prefix_cache: Mutex<SessionPrefixCache>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentLineage {
    pub session_id: String,
    pub parent_session_id: String,
    pub parent_run_id: String,
    pub parent_call_id: String,
    pub child_run_id: String,
}

impl SessionManager {
    /// Create a new SessionManager backed by the shared storage.
    pub fn new(storage: super::memory::storage::Storage) -> Self {
        Self {
            storage,
            prefix_cache: Mutex::new(SessionPrefixCache::default()),
        }
    }

    fn snapshot_path(session_id: &str) -> std::path::PathBuf {
        crate::paths::session_messages_snapshot_path(session_id)
    }

    fn transcript_prefix_sha256_items<M: SessionMsgRef>(messages: &[M]) -> Result<String> {
        let mut hasher = Sha256::new();
        hasher.update(b"[");
        for (idx, item) in messages.iter().enumerate() {
            if idx > 0 {
                hasher.update(b",");
            }
            let mut w = Sha256Writer(&mut hasher);
            serde_json::to_writer(&mut w, &SnapshotMessageRef::from_message(item.as_message()))?;
        }
        hasher.update(b"]");
        Ok(hex::encode(hasher.finalize()))
    }

    fn transcript_prefix_sha256(messages: &[Message]) -> Result<String> {
        Self::transcript_prefix_sha256_items(messages)
    }

    /// Persist the compactable model window separately from the canonical
    /// transcript. `source_message_count` plus the prefix hash lets the next
    /// Run safely append messages written after this checkpoint while
    /// rejecting checkpoints from a rewound or otherwise rewritten branch.
    pub fn save_model_window_checkpoint(
        &self,
        session_id: &str,
        model_id: &str,
        full_transcript: &[Message],
        model_window: &[Message],
    ) -> Result<()> {
        let source_prefix_sha256 = Self::transcript_prefix_sha256(full_transcript)?;
        self.save_model_window_checkpoint_with_hash(
            session_id,
            model_id,
            full_transcript.len(),
            &source_prefix_sha256,
            model_window,
        )
    }

    /// O(1)-hash variant of [`save_model_window_checkpoint`] when the caller
    /// already maintains an [`IncrementalTranscriptHasher`].
    pub(crate) fn save_model_window_checkpoint_with_hash(
        &self,
        session_id: &str,
        model_id: &str,
        source_message_count: usize,
        source_prefix_sha256: &str,
        model_window: &[Message],
    ) -> Result<()> {
        let messages_json = serde_json::to_string(&SnapshotMessagesRef(model_window))?;
        let now = Utc::now().to_rfc3339();
        self.storage.conn().execute(
            "INSERT INTO session_model_windows
                (session_id, source_message_count, source_prefix_sha256, model_id, messages_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(session_id) DO UPDATE SET
                source_message_count = excluded.source_message_count,
                source_prefix_sha256 = excluded.source_prefix_sha256,
                model_id = excluded.model_id,
                messages_json = excluded.messages_json,
                updated_at = excluded.updated_at",
            rusqlite::params![
                session_id,
                source_message_count as i64,
                source_prefix_sha256,
                model_id,
                messages_json,
                now,
            ],
        )?;
        Ok(())
    }

    /// Atomically persist the live canonical transcript and the compacted
    /// model window that hashes it. This path deliberately leaves the session
    /// and prompt lifecycle running; terminal persistence finishes them later.
    pub fn save_live_model_window_checkpoint(
        &self,
        session_id: &str,
        prompt_id: Option<&str>,
        model_id: &str,
        full_transcript: &[Message],
        model_window: &[Message],
    ) -> Result<()> {
        self.save_live_model_window_checkpoint_impl(
            session_id,
            prompt_id,
            model_id,
            full_transcript,
            model_window,
            None,
        )
    }

    /// Zero-copy `Arc<Message>` + precomputed SHA-256 variant of
    /// [`save_live_model_window_checkpoint`].
    pub(crate) fn save_live_model_window_checkpoint_arc(
        &self,
        session_id: &str,
        prompt_id: Option<&str>,
        model_id: &str,
        full_transcript: &[Arc<Message>],
        model_window: &[Message],
        precomputed_prefix_sha256: Option<&str>,
    ) -> Result<()> {
        self.save_live_model_window_checkpoint_impl(
            session_id,
            prompt_id,
            model_id,
            full_transcript,
            model_window,
            precomputed_prefix_sha256,
        )
    }

    fn save_live_model_window_checkpoint_impl<M: SessionMsgRef>(
        &self,
        session_id: &str,
        prompt_id: Option<&str>,
        model_id: &str,
        full_transcript: &[M],
        model_window: &[Message],
        precomputed_prefix_sha256: Option<&str>,
    ) -> Result<()> {
        validate_transcript_items(full_transcript)?;
        let meta = self
            .get_meta(session_id)?
            .ok_or_else(|| anyhow::anyhow!("session '{session_id}' does not exist"))?;
        self.save_full_impl(
            Some(session_id),
            full_transcript,
            &meta.cwd,
            &meta.model_used,
            None,
            "main",
            None,
            prompt_id,
            Some((model_id, model_window, precomputed_prefix_sha256)),
            false,
        )?;
        let snapshot = Self::snapshot_path(session_id);
        if snapshot.exists() {
            std::fs::remove_file(snapshot)?;
        }
        Ok(())
    }

    /// Restore a model-window checkpoint and append any canonical messages
    /// added since it was written. Returns `None` for stale/rewound branches.
    pub fn load_model_window_checkpoint(
        &self,
        session_id: &str,
        full_transcript: &[Message],
        active_model_id: &str,
    ) -> Result<Option<Vec<Message>>> {
        let checkpoint: Option<(usize, String, String, String)> = self
            .storage
            .read_conn()
            .query_row(
                "SELECT source_message_count, source_prefix_sha256, model_id, messages_json
                 FROM session_model_windows WHERE session_id = ?1",
                rusqlite::params![session_id],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)? as usize,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((source_message_count, expected_hash, checkpoint_model_id, messages_json)) =
            checkpoint
        else {
            return Ok(None);
        };
        if source_message_count > full_transcript.len()
            || Self::transcript_prefix_sha256(&full_transcript[..source_message_count])?
                != expected_hash
        {
            self.storage.conn().execute(
                "DELETE FROM session_model_windows WHERE session_id = ?1",
                rusqlite::params![session_id],
            )?;
            return Ok(None);
        }

        let persisted_window: Vec<Message> = serde_json::from_str(&messages_json)?;
        let mut model_window = messages_from_snapshot(persisted_window);
        model_window.extend_from_slice(&full_transcript[source_message_count..]);
        if checkpoint_model_id != active_model_id {
            crate::hygiene::strip_all_thinking(&mut model_window);
        }
        Ok(Some(model_window))
    }

    /// Messages the next Run would seed into the model window: compacted
    /// checkpoint when valid, otherwise the canonical transcript. Used by
    /// idle context-usage estimates so the ring matches create_run restore.
    pub fn model_context_messages_for_usage(
        &self,
        session_id: &str,
        active_model_id: &str,
    ) -> Vec<Message> {
        let full = self
            .resume(session_id)
            .ok()
            .flatten()
            .map(|session| session.messages)
            .unwrap_or_default();
        match self.load_model_window_checkpoint(session_id, &full, active_model_id) {
            Ok(Some(window)) => window,
            Ok(None) => full,
            Err(error) => {
                tracing::warn!(
                    %error,
                    session_id,
                    "failed to load model-window for idle usage"
                );
                full
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn model_window_checkpoint_shape(
        &self,
        session_id: &str,
    ) -> Result<Option<(usize, usize)>> {
        self.storage
            .conn()
            .query_row(
                "SELECT source_message_count, messages_json
                 FROM session_model_windows WHERE session_id = ?1",
                rusqlite::params![session_id],
                |row| {
                    let source_message_count = row.get::<_, i64>(0)? as usize;
                    let messages_json: String = row.get(1)?;
                    let messages: Vec<Message> =
                        serde_json::from_str(&messages_json).map_err(|error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                messages_json.len(),
                                rusqlite::types::Type::Text,
                                Box::new(error),
                            )
                        })?;
                    Ok((source_message_count, messages.len()))
                },
            )
            .optional()
            .map_err(Into::into)
    }

    /// Atomically promote the runtime's raw transcript snapshot into SQLite.
    /// Returns false when no snapshot exists.
    pub fn commit_snapshot(&self, session_id: &str) -> Result<bool> {
        let path = Self::snapshot_path(session_id);
        if !path.exists() {
            return Ok(false);
        }
        if let (Some(meta), Ok(modified)) =
            (self.get_meta(session_id)?, path.metadata()?.modified())
        {
            let snapshot_time: chrono::DateTime<Utc> = modified.into();
            if let Ok(sqlite_time) = chrono::DateTime::parse_from_rfc3339(&meta.updated_at) {
                if snapshot_time <= sqlite_time.with_timezone(&Utc) {
                    std::fs::remove_file(&path)?;
                    return Ok(false);
                }
            }
        }
        let json = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "failed to read legacy snapshot; skipping");
                return Ok(false);
            }
        };
        let messages: Vec<Message> = match serde_json::from_str(&json) {
            Ok(msgs) => msgs,
            Err(e) => {
                // Never permanently brick session resume because of a truncated legacy snapshot file.
                let quarantine = path.with_extension("json.corrupt");
                tracing::warn!(
                    path = %path.display(),
                    quarantine = %quarantine.display(),
                    error = %e,
                    "corrupt legacy session snapshot quarantined; falling back to SQLite"
                );
                let _ = std::fs::rename(&path, &quarantine);
                return Ok(false);
            }
        };
        if let Err(e) = validate_transcript(&messages) {
            let quarantine = path.with_extension("json.invalid");
            tracing::warn!(
                path = %path.display(),
                quarantine = %quarantine.display(),
                error = %e,
                "invalid legacy session snapshot quarantined; falling back to SQLite"
            );
            let _ = std::fs::rename(&path, &quarantine);
            return Ok(false);
        }
        self.save_canonical_transcript(session_id, &messages)?;
        Ok(true)
    }

    /// Replace a session with the exact full (uncompressed) transcript.
    /// UI projections must never call this path. Compaction must never feed
    /// the model window into this API — only the dual-track full transcript.
    pub fn save_canonical_transcript(&self, session_id: &str, messages: &[Message]) -> Result<()> {
        self.save_canonical_transcript_inner(session_id, messages, None)
    }

    /// Like [`save_canonical_transcript`], but forces the latest prompt group to
    /// use the pre-created lifecycle `prompt_id` (source of truth for rewind).
    pub fn save_canonical_transcript_for_prompt(
        &self,
        session_id: &str,
        messages: &[Message],
        prompt_id: &str,
    ) -> Result<()> {
        self.save_canonical_transcript_inner(session_id, messages, Some(prompt_id))
    }

    /// Atomically persist the terminal canonical transcript AND the model-window
    /// checkpoint in a single SQLite transaction using zero-copy `Arc<Message>`
    /// pointers and an optional precomputed prefix SHA-256 digest.
    pub(crate) fn save_canonical_transcript_and_checkpoint_arc(
        &self,
        session_id: &str,
        messages: &[Arc<Message>],
        prompt_id: &str,
        model_id: &str,
        model_window: &[Message],
        precomputed_prefix_sha256: Option<&str>,
    ) -> Result<()> {
        validate_transcript_items(messages)?;
        let meta = self
            .get_meta(session_id)?
            .ok_or_else(|| anyhow::anyhow!("session '{session_id}' does not exist"))?;
        self.save_full_impl(
            Some(session_id),
            messages,
            &meta.cwd,
            &meta.model_used,
            None,
            "main",
            None,
            Some(prompt_id),
            Some((model_id, model_window, precomputed_prefix_sha256)),
            true,
        )?;
        let snapshot = Self::snapshot_path(session_id);
        if snapshot.exists() {
            std::fs::remove_file(snapshot)?;
        }
        Ok(())
    }

    fn save_canonical_transcript_inner(
        &self,
        session_id: &str,
        messages: &[Message],
        binding_prompt_id: Option<&str>,
    ) -> Result<()> {
        validate_transcript(messages)?;
        let meta = self
            .get_meta(session_id)?
            .ok_or_else(|| anyhow::anyhow!("session '{session_id}' does not exist"))?;
        self.save_full(
            Some(session_id),
            messages,
            &meta.cwd,
            &meta.model_used,
            None,
            "main",
            None,
            binding_prompt_id,
            None,
            true,
        )?;
        let snapshot = Self::snapshot_path(session_id);
        if snapshot.exists() {
            std::fs::remove_file(snapshot)?;
        }
        Ok(())
    }

    /// Rewind the canonical transcript to immediately before a prompt. The
    /// retried user message is appended by the next Run.
    pub fn truncate_before_prompt(&self, session_id: &str, prompt_id: &str) -> Result<()> {
        let resumed = self
            .resume(session_id)?
            .ok_or_else(|| anyhow::anyhow!("session '{session_id}' does not exist"))?;
        let target = resumed
            .prompts
            .iter()
            .find(|prompt| prompt.id == prompt_id)
            .ok_or_else(|| anyhow::anyhow!("prompt '{prompt_id}' does not exist in session"))?;
        let messages: Vec<Message> = resumed
            .prompts
            .iter()
            .filter(|prompt| prompt.turn_index < target.turn_index)
            .flat_map(|prompt| prompt.messages.clone())
            .collect();
        self.save_canonical_transcript(session_id, &messages)
    }

    // ── Prompt lifecycle ────────────────────────────────────────────

    /// Create a prompt record with status='running' when a Run starts.
    /// Returns (prompt_id, turn_index).
    ///
    /// The prompt is later updated via [`finish_prompt`] when the Run
    /// completes / is cancelled / fails. On startup, any prompt still
    /// in 'running' state is repaired to 'interrupted' (zombie recovery).
    pub fn create_prompt(&self, session_id: &str, model: &str) -> Result<(String, u32)> {
        let db = self.storage.conn();
        let now = chrono::Utc::now().to_rfc3339();
        let prompt_id = uuid::Uuid::new_v4().to_string();

        // Compute the next turn_index atomically.
        let turn_index: u32 = db
            .query_row(
                "SELECT COALESCE(MAX(turn_index), -1) + 1 FROM prompts WHERE session_id = ?1",
                rusqlite::params![session_id],
                |row| row.get::<_, i64>(0).map(|v| v as u32),
            )
            .unwrap_or(0);

        db.execute(
            "INSERT INTO prompts (id, session_id, turn_index, model, status, started_at, created_at) \
             VALUES (?1, ?2, ?3, ?4, 'running', ?5, ?5)",
            rusqlite::params![prompt_id, session_id, turn_index, model, now],
        )?;

        // Bump session activity so sidebar ordering reflects a new user turn immediately.
        db.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            rusqlite::params![now, session_id],
        )?;

        Ok((prompt_id, turn_index))
    }

    /// Update a prompt's status and ended_at when a Run finishes.
    pub fn finish_prompt(
        &self,
        prompt_id: &str,
        status: &str,
        token_usage: &serde_json::Value,
    ) -> Result<()> {
        let db = self.storage.conn();
        let now = chrono::Utc::now().to_rfc3339();
        let token_str = serde_json::to_string(token_usage).unwrap_or_else(|_| "{}".to_string());
        db.execute(
            "UPDATE prompts SET status = ?1, ended_at = ?2, token_usage = ?3 WHERE id = ?4",
            rusqlite::params![status, now, token_str, prompt_id],
        )?;
        Ok(())
    }

    /// Repair zombie prompts: any prompt still in 'running' state on
    /// startup was interrupted by a crash / restart / power loss.
    ///
    /// The `ended_at` timestamp is derived from the last session message
    /// (if any were saved before the crash), falling back to the prompt's
    /// `started_at`, then to the current time.
    pub fn repair_zombie_prompts(&self) -> Result<usize> {
        let db = self.storage.conn();
        let now = chrono::Utc::now().to_rfc3339();
        let count = db.execute(
            "UPDATE prompts SET status = 'interrupted', ended_at = COALESCE( \
             (SELECT sm.created_at FROM session_messages sm \
              WHERE sm.session_id = prompts.session_id \
              ORDER BY sm.msg_index DESC LIMIT 1), \
             prompts.started_at, ?1) \
             WHERE status = 'running'",
            rusqlite::params![now],
        )?;
        Ok(count)
    }

    // ── Save ────────────────────────────────────────────────────────

    /// Save the current conversation as a session.
    /// If `session_id` is provided, updates the existing session.
    /// Otherwise creates a new one. Returns the session ID.
    pub fn save(
        &self,
        session_id: Option<&str>,
        messages: &[Message],
        cwd: &str,
        model_used: &str,
    ) -> Result<String> {
        self.save_with_project(session_id, messages, cwd, model_used, None)
    }

    /// Save with an associated project.
    pub fn save_with_project(
        &self,
        session_id: Option<&str>,
        messages: &[Message],
        cwd: &str,
        model_used: &str,
        project_id: Option<&str>,
    ) -> Result<String> {
        self.save_full(
            session_id, messages, cwd, model_used, None, "main", project_id, None, None, true,
        )
    }

    /// Save a subagent session, linked to a parent session.
    /// Kept for backward-compat; prefer `save_subagent_with_messages`.
    pub fn save_subagent(
        &self,
        subagent_id: &str,
        result: &impl SubagentResultLike,
    ) -> Result<String> {
        let messages = vec![
            Message::user(&format!("Subagent task: {}", subagent_id)),
            Message::assistant(&result.summary_for_session()),
        ];
        self.save_full(
            None, // always create new
            &messages, "", "subagent", None, "subagent", None, None, None, true,
        )
    }

    /// Save a subagent session with the full message history.
    ///
    /// Unlike `save_subagent` which only stores a 2-message summary, this
    /// preserves the complete subagent conversation (tool calls, results,
    /// reasoning) so it can be inspected later.
    pub fn save_subagent_with_messages(
        &self,
        subagent_id: &str,
        messages: &[Message],
        parent_session_id: Option<&str>,
        parent_run_id: Option<&str>,
        parent_call_id: Option<&str>,
    ) -> Result<String> {
        let (session_id, prompt_id) = self.pre_allocate_subagent_session(
            subagent_id,
            parent_session_id,
            parent_run_id,
            parent_call_id,
        )?;
        self.finalize_subagent_session(&session_id, &prompt_id, subagent_id, messages)?;
        Ok(session_id)
    }

    /// Create a child session + prompt before the subagent runs so todo tools
    /// can bind to a durable `(session_id, prompt_id)` during execution.
    ///
    /// Inherits the parent session's `project_id` (and cwd when present) so the
    /// child stays under the same project — never an empty project_id that the
    /// adhoc-chat migration would later scoop up.
    pub fn pre_allocate_subagent_session(
        &self,
        subagent_id: &str,
        parent_session_id: Option<&str>,
        parent_run_id: Option<&str>,
        parent_call_id: Option<&str>,
    ) -> Result<(String, String)> {
        let mut db = self.storage.conn();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();
        let session_id = uuid::Uuid::new_v4().to_string();
        let prompt_id = uuid::Uuid::new_v4().to_string();
        let title = format!("Subagent: {subagent_id}");
        let parent = parent_session_id.unwrap_or("");

        let (project_id, cwd) = if parent.is_empty() {
            (String::new(), String::new())
        } else {
            tx.prepare_cached(
                "SELECT COALESCE(project_id, ''), COALESCE(cwd, '') FROM sessions WHERE id = ?1",
            )?
            .query_row(rusqlite::params![parent], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap_or_else(|_| (String::new(), String::new()))
        };

        tx.prepare_cached(
            "INSERT INTO sessions (id, title, start_time, message_count, prompt_count, cwd, model_used, parent_session_id, session_type, project_id, mode, created_at, updated_at) \
             VALUES (?1, ?2, ?3, 0, 1, ?4, 'subagent', ?5, 'subagent', ?6, 'build', ?3, ?3)",
        )?
        .execute(rusqlite::params![session_id, title, now, cwd, parent, project_id])?;
        tx.prepare_cached(
            "INSERT INTO prompts (id, session_id, turn_index, model, status, started_at, created_at) \
             VALUES (?1, ?2, 0, 'subagent', 'running', ?3, ?3)",
        )?
        .execute(rusqlite::params![prompt_id, session_id, now])?;
        let child_run_id = uuid::Uuid::new_v4().to_string();
        tx.prepare_cached(
            "INSERT OR REPLACE INTO subagent_lineage \
             (session_id, parent_session_id, parent_run_id, parent_call_id, child_run_id, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?
        .execute(rusqlite::params![
            session_id,
            parent,
            parent_run_id.unwrap_or(""),
            parent_call_id.unwrap_or(""),
            child_run_id,
            now,
        ])?;
        tx.commit()?;
        Ok((session_id, prompt_id))
    }

    /// Pre-allocate child sessions + prompts + lineage rows for an entire
    /// `subagents` batch in ONE atomic `BEGIN IMMEDIATE` transaction (1 parent
    /// metadata lookup, 1 WAL commit instead of `N` lock acquisitions).
    pub fn pre_allocate_subagent_sessions_batch(
        &self,
        subagent_ids: &[&str],
        parent_session_id: Option<&str>,
        parent_run_id: Option<&str>,
        parent_call_id: Option<&str>,
    ) -> Result<Vec<(String, String)>> {
        if subagent_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut db = self.storage.conn();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();
        let parent = parent_session_id.unwrap_or("");
        let run_id = parent_run_id.unwrap_or("");
        let call_id = parent_call_id.unwrap_or("");

        let (project_id, cwd) = if parent.is_empty() {
            (String::new(), String::new())
        } else {
            tx.prepare_cached(
                "SELECT COALESCE(project_id, ''), COALESCE(cwd, '') FROM sessions WHERE id = ?1",
            )?
            .query_row(rusqlite::params![parent], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap_or_else(|_| (String::new(), String::new()))
        };

        let mut allocated = Vec::with_capacity(subagent_ids.len());
        {
            let mut ins_session = tx.prepare_cached(
                "INSERT INTO sessions (id, title, start_time, message_count, prompt_count, cwd, model_used, parent_session_id, session_type, project_id, mode, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, 0, 1, ?4, 'subagent', ?5, 'subagent', ?6, 'build', ?3, ?3)",
            )?;
            let mut ins_prompt = tx.prepare_cached(
                "INSERT INTO prompts (id, session_id, turn_index, model, status, started_at, created_at) \
                 VALUES (?1, ?2, 0, 'subagent', 'running', ?3, ?3)",
            )?;
            let mut ins_lineage = tx.prepare_cached(
                "INSERT OR REPLACE INTO subagent_lineage \
                 (session_id, parent_session_id, parent_run_id, parent_call_id, child_run_id, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for subagent_id in subagent_ids {
                let session_id = uuid::Uuid::new_v4().to_string();
                let prompt_id = uuid::Uuid::new_v4().to_string();
                let child_run_id = uuid::Uuid::new_v4().to_string();
                let title = format!("Subagent: {subagent_id}");
                ins_session.execute(rusqlite::params![
                    session_id,
                    title,
                    now,
                    cwd,
                    parent,
                    project_id
                ])?;
                ins_prompt.execute(rusqlite::params![prompt_id, session_id, now])?;
                ins_lineage.execute(rusqlite::params![
                    session_id,
                    parent,
                    run_id,
                    call_id,
                    child_run_id,
                    now,
                ])?;
                allocated.push((session_id, prompt_id));
            }
        }
        tx.commit()?;
        Ok(allocated)
    }

    /// Persist subagent messages into a pre-allocated session/prompt.
    pub fn finalize_subagent_session(
        &self,
        session_id: &str,
        prompt_id: &str,
        subagent_id: &str,
        messages: &[Message],
    ) -> Result<()> {
        let mut full_messages = Vec::with_capacity(messages.len() + 1);
        full_messages.push(Message::user(&format!("Subagent task: {}", subagent_id)));
        full_messages.extend_from_slice(messages);
        self.save_full(
            Some(session_id),
            &full_messages,
            "",
            "subagent",
            None,
            "subagent",
            None,
            Some(prompt_id),
            None,
            true,
        )?;
        let _ = self.finish_prompt(prompt_id, "completed", &serde_json::json!({}));
        Ok(())
    }

    /// Zero-deep-clone subagent session finalization with explicit terminal prompt
    /// status (`"completed"`, `"failed"`, `"cancelled"`, `"aborted"`).
    pub fn finalize_subagent_session_with_status(
        &self,
        session_id: &str,
        prompt_id: &str,
        subagent_id: &str,
        messages: &[Arc<Message>],
        status: &str,
    ) -> Result<()> {
        let mut full_messages = Vec::with_capacity(messages.len() + 1);
        full_messages.push(Arc::new(Message::user(&format!(
            "Subagent task: {}",
            subagent_id
        ))));
        full_messages.extend(messages.iter().cloned());
        self.save_full_impl(
            Some(session_id),
            &full_messages,
            "",
            "subagent",
            None,
            "subagent",
            None,
            Some(prompt_id),
            None,
            true,
        )?;
        let _ = self.finish_prompt(prompt_id, status, &serde_json::json!({}));
        Ok(())
    }

    /// Persist canonical `Arc<Message>` transcript and model-window checkpoint in
    /// one atomic `BEGIN IMMEDIATE` transaction (zero deep message clones).
    pub fn save_with_checkpoint_arc(
        &self,
        session_id: Option<&str>,
        messages: &[Arc<Message>],
        cwd: &str,
        model_used: &str,
        model_window: &[Message],
    ) -> Result<String> {
        self.save_full_impl(
            session_id,
            messages,
            cwd,
            model_used,
            None,
            "main",
            None,
            None,
            Some((model_used, model_window, None)),
            false,
        )
    }

    pub fn subagent_lineage(&self, session_id: &str) -> Result<Option<SubagentLineage>> {
        let db = self.storage.read_conn();
        let mut stmt = db.prepare(
            "SELECT session_id, parent_session_id, parent_run_id, parent_call_id, child_run_id \
             FROM subagent_lineage WHERE session_id = ?1",
        )?;
        let mut rows = stmt.query(rusqlite::params![session_id])?;
        Ok(rows.next()?.map(|row| SubagentLineage {
            session_id: row.get(0).unwrap_or_default(),
            parent_session_id: row.get(1).unwrap_or_default(),
            parent_run_id: row.get(2).unwrap_or_default(),
            parent_call_id: row.get(3).unwrap_or_default(),
            child_run_id: row.get(4).unwrap_or_default(),
        }))
    }

    /// Save with full control over parent, type, and project.
    ///
    /// When `binding_prompt_id` is set, the last prompt group is forced to use
    /// that id so the pre-created lifecycle row remains the rewind key.
    fn save_full(
        &self,
        session_id: Option<&str>,
        messages: &[Message],
        cwd: &str,
        model_used: &str,
        parent_session_id: Option<&str>,
        session_type: &str,
        project_id: Option<&str>,
        binding_prompt_id: Option<&str>,
        model_window_checkpoint: Option<(&str, &[Message])>,
        mark_ended: bool,
    ) -> Result<String> {
        self.save_full_impl(
            session_id,
            messages,
            cwd,
            model_used,
            parent_session_id,
            session_type,
            project_id,
            binding_prompt_id,
            model_window_checkpoint.map(|(m, w)| (m, w, None)),
            mark_ended,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn save_full_impl<M: SessionMsgRef>(
        &self,
        session_id: Option<&str>,
        messages: &[M],
        cwd: &str,
        model_used: &str,
        parent_session_id: Option<&str>,
        session_type: &str,
        project_id: Option<&str>,
        binding_prompt_id: Option<&str>,
        model_window_checkpoint: Option<(&str, &[Message], Option<&str>)>,
        mark_ended: bool,
    ) -> Result<String> {
        let mut db = self.storage.conn();

        // Wrap everything in a BEGIN IMMEDIATE transaction so concurrent WAL
        // writers obey `busy_timeout` instead of failing on deferred upgrade,
        // and any crash before commit rolls back cleanly.
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();
        let msg_count = messages.len() as u32;

        let exists = match session_id {
            Some(id) => {
                let mut stmt = tx.prepare_cached("SELECT 1 FROM sessions WHERE id = ?1")?;
                stmt.exists(rusqlite::params![id])?
            }
            None => false,
        };

        let id = if exists {
            let id = session_id.unwrap();
            // Update existing session metadata (messages are diffed incrementally below).
            if mark_ended {
                tx.execute(
                    "UPDATE sessions SET message_count = ?1, prompt_count = ?2, updated_at = ?3, end_time = ?4, cwd = ?5, model_used = ?6 WHERE id = ?7",
                    rusqlite::params![msg_count, 0, now, now, cwd, model_used, id],
                )?;
            } else {
                tx.execute(
                    "UPDATE sessions SET message_count = ?1, prompt_count = ?2, updated_at = ?3, cwd = ?4, model_used = ?5 WHERE id = ?6",
                    rusqlite::params![msg_count, 0, now, cwd, model_used, id],
                )?;
            }
            id.to_string()
        } else {
            let new_id = session_id
                .map(|s| s.to_string())
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            // Auto-generate title from first user message
            let title = Self::auto_title_items(messages);
            let parent = parent_session_id.unwrap_or("");
            let proj = project_id.unwrap_or("");
            tx.execute(
                "INSERT INTO sessions (id, title, start_time, message_count, prompt_count, cwd, model_used, parent_session_id, session_type, project_id, mode, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)",
                rusqlite::params![new_id, title, now, msg_count, 0, cwd, model_used, parent, session_type, proj, "build", now],
            )?;
            new_id
        };

        // Split messages into prompt ranges (each User message starts a new prompt).
        let prompt_ranges = Self::split_into_prompt_ranges(messages);
        let prompt_count = prompt_ranges.len() as u32;

        // Update prompt count
        tx.execute(
            "UPDATE sessions SET prompt_count = ?1 WHERE id = ?2",
            rusqlite::params![prompt_count, id],
        )?;

        tx.execute(
            "DELETE FROM prompts WHERE session_id = ?1 AND turn_index >= ?2",
            rusqlite::params![id, prompt_count as i64],
        )?;

        // Load all existing prompt rows for this session in ONE query instead of P queries.
        let mut existing_prompts: HashMap<i64, (String, String)> = HashMap::new();
        if exists {
            let mut stmt = tx.prepare_cached(
                "SELECT turn_index, id, COALESCE(model, '') FROM prompts WHERE session_id = ?1",
            )?;
            let rows = stmt.query_map(rusqlite::params![id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            for row in rows {
                let (turn_idx, pid, pmodel) = row?;
                existing_prompts.insert(turn_idx, (pid, pmodel));
            }
        }

        // Upsert prompts (preserve lifecycle status for existing ones)
        // and collect resolved prompt_ids for incremental message diffing.
        let last_prompt_idx = prompt_ranges.len().saturating_sub(1);
        let mut resolved_prompt_ids: Vec<String> = Vec::with_capacity(prompt_ranges.len());
        for (prompt_idx, range) in prompt_ranges.iter().enumerate() {
            let turn_idx = prompt_idx as i64;
            let prompt_model = messages[range.clone()]
                .iter()
                .find_map(|m| m.as_message().model.as_deref())
                .unwrap_or(model_used);

            let existing_prompt = existing_prompts.get(&turn_idx);

            let prompt_id = if prompt_idx == last_prompt_idx {
                if let Some(bound) = binding_prompt_id {
                    // Canonical lifecycle id wins over turn_index guessing.
                    if let Some((existing, _)) = existing_prompt {
                        if existing != bound {
                            tx.execute(
                                "DELETE FROM prompts WHERE id = ?1",
                                rusqlite::params![existing],
                            )?;
                        }
                    }
                    let bound_exists: bool = tx
                        .prepare_cached("SELECT 1 FROM prompts WHERE id = ?1")?
                        .query_row(rusqlite::params![bound], |_| Ok(true))
                        .unwrap_or(false);
                    if bound_exists {
                        tx.execute(
                            "UPDATE prompts SET session_id = ?1, turn_index = ?2, model = ?3 WHERE id = ?4",
                            rusqlite::params![id, turn_idx, prompt_model, bound],
                        )?;
                    } else {
                        tx.execute(
                            "INSERT INTO prompts (id, session_id, turn_index, model, status, started_at, created_at) \
                             VALUES (?1, ?2, ?3, ?4, 'completed', ?5, ?5)",
                            rusqlite::params![bound, id, turn_idx, prompt_model, now],
                        )?;
                    }
                    bound.to_string()
                } else if let Some((pid, existing_model)) = existing_prompt {
                    if existing_model != prompt_model {
                        tx.execute(
                            "UPDATE prompts SET model = ?1 WHERE id = ?2",
                            rusqlite::params![prompt_model, pid],
                        )?;
                    }
                    pid.clone()
                } else {
                    let pid = uuid::Uuid::new_v4().to_string();
                    tx.execute(
                        "INSERT INTO prompts (id, session_id, turn_index, model, status, started_at, created_at) \
                         VALUES (?1, ?2, ?3, ?4, 'completed', ?5, ?5)",
                        rusqlite::params![pid, id, turn_idx, prompt_model, now],
                    )?;
                    pid
                }
            } else if let Some((pid, existing_model)) = existing_prompt {
                // Skip redundant write when existing historical prompt model is unchanged.
                if existing_model != prompt_model {
                    tx.execute(
                        "UPDATE prompts SET model = ?1 WHERE id = ?2",
                        rusqlite::params![prompt_model, pid],
                    )?;
                }
                pid.clone()
            } else {
                // New prompt (legacy or fresh session without pre-created prompts).
                let pid = uuid::Uuid::new_v4().to_string();
                tx.execute(
                    "INSERT INTO prompts (id, session_id, turn_index, model, status, started_at, created_at) \
                     VALUES (?1, ?2, ?3, ?4, 'completed', ?5, ?5)",
                    rusqlite::params![pid, id, turn_idx, prompt_model, now],
                )?;
                pid
            };
            resolved_prompt_ids.push(prompt_id);
        }

        // Map every global msg_index -> prompt_idx in O(N) without cloning Strings.
        let mut msg_prompt_idx: Vec<usize> = Vec::with_capacity(messages.len());
        for (prompt_idx, range) in prompt_ranges.iter().enumerate() {
            for _ in range.clone() {
                msg_prompt_idx.push(prompt_idx);
            }
        }

        // Incremental O(delta) message persistence:
        // 1. Fast path: validate our bounded in-memory prefix cache against SQLite's
        //    `(PRAGMA data_version, COUNT(*), MAX(msg_index), MAX(id))` in O(log N)
        //    without SELECTing megabytes of historical rows. Live `Arc<Message>` rows
        //    are verified in O(1) via `Weak::ptr_eq`; others via streaming SHA-256.
        // 2. Cold fallback: stream existing rows one-by-one from SQLite, comparing
        //    on the fly and populating the prefix cache for subsequent turns.
        let data_version: i64 = tx
            .query_row("PRAGMA data_version", [], |row| row.get(0))
            .unwrap_or(0);
        let (db_count, db_max_idx, db_max_row_id): (usize, i64, i64) = if exists {
            tx.prepare_cached(
                "SELECT COUNT(*), COALESCE(MAX(msg_index), -1), COALESCE(MAX(id), 0) \
                 FROM session_messages WHERE session_id = ?1",
            )?
            .query_row(rusqlite::params![id], |row| {
                Ok((row.get::<_, i64>(0)? as usize, row.get(1)?, row.get(2)?))
            })?
        } else {
            (0, -1, 0)
        };

        let mut cached_prefix_rows: Vec<CachedSessionRow> = Vec::new();
        let mut first_diff: Option<usize> = None;
        let mut has_stale_tail = false;

        if exists && db_count > 0 && db_max_idx == db_count as i64 - 1 {
            let mut cache = self.prefix_cache.lock();
            if let Some(entry) = cache.touch_get(&id)
                && entry.data_version == data_version
                && entry.db_max_row_id == db_max_row_id
                && entry.rows.len() == db_count
            {
                let limit = messages.len().min(entry.rows.len());
                let mut diff = 0usize;
                while diff < limit {
                    let cached_row = &entry.rows[diff];
                    let prompt_id = resolved_prompt_ids[msg_prompt_idx[diff]].as_str();
                    if cached_row.prompt_id != prompt_id {
                        break;
                    }
                    let item = &messages[diff];
                    if cached_row.same_live_arc(item.arc_ptr())
                        || cached_row.digest == compute_row_digest_from_msg(prompt_id, item.as_message())
                    {
                        diff += 1;
                    } else {
                        break;
                    }
                }
                first_diff = Some(diff);
                has_stale_tail = db_count > diff;
                cached_prefix_rows.reserve(messages.len());
                for i in 0..diff {
                    let prev = &entry.rows[i];
                    let weak_arc = messages[i].weak_arc().or_else(|| prev.weak_arc.clone());
                    cached_prefix_rows.push(CachedSessionRow {
                        prompt_id: prev.prompt_id.clone(),
                        weak_arc,
                        digest: prev.digest,
                    });
                }
            }
        } else if !exists || db_count == 0 {
            first_diff = Some(0);
            has_stale_tail = false;
        }

        let first_diff = if let Some(diff) = first_diff {
            diff
        } else {
            // Cold fallback: stream existing rows one-by-one without materializing all blobs in RAM.
            let mut stmt = tx.prepare_cached(
                "SELECT msg_index, COALESCE(prompt_id, ''), role, COALESCE(content, ''), \
                        COALESCE(tool_calls, '[]'), COALESCE(tool_call_id, ''), \
                        COALESCE(name, ''), COALESCE(model, ''), COALESCE(metadata, '{}') \
                 FROM session_messages WHERE session_id = ?1 ORDER BY msg_index ASC",
            )?;
            let mut rows = stmt.query(rusqlite::params![id])?;
            let mut diff = 0usize;
            let mut stale = false;
            while let Some(row) = rows.next()? {
                let row_idx: i64 = row.get(0)?;
                if diff >= messages.len() || row_idx != diff as i64 {
                    stale = true;
                    break;
                }
                let ep: String = row.get(1)?;
                let er: String = row.get(2)?;
                let ec: String = row.get(3)?;
                let etc: String = row.get(4)?;
                let etid: String = row.get(5)?;
                let en: String = row.get(6)?;
                let em: String = row.get(7)?;
                let emeta: String = row.get(8)?;

                let prompt_id = resolved_prompt_ids[msg_prompt_idx[diff]].as_str();
                let msg = messages[diff].as_message();
                let role_str = msg.role.to_string();
                let content = msg.content.as_deref().unwrap_or("");
                let tool_call_id = msg.tool_call_id.as_deref().unwrap_or("");
                let name = msg.name.as_deref().unwrap_or("");
                let model = msg.model.as_deref().unwrap_or("");

                let basic_eq = ep == prompt_id
                    && er == role_str
                    && ec == content
                    && etid == tool_call_id
                    && en == name
                    && em == model;
                if basic_eq {
                    let ptc = if msg.tool_calls.is_none() {
                        std::borrow::Cow::Borrowed("null")
                    } else {
                        std::borrow::Cow::Owned(
                            serde_json::to_string(&msg.tool_calls)
                                .unwrap_or_else(|_| "[]".to_string()),
                        )
                    };
                    let pmeta = if msg.metadata.is_none()
                        && msg.reasoning.as_ref().is_none_or(|r| r.is_empty())
                        && msg.images.as_ref().is_none_or(|imgs| imgs.is_empty())
                    {
                        std::borrow::Cow::Borrowed("null")
                    } else {
                        std::borrow::Cow::Owned(
                            serde_json::to_string(&merge_ephemeral_into_metadata(msg))
                                .unwrap_or_else(|_| "{}".to_string()),
                        )
                    };
                    if etc == ptc && emeta == pmeta {
                        let digest = compute_row_digest_from_cols(
                            prompt_id,
                            &role_str,
                            content,
                            &ptc,
                            tool_call_id,
                            name,
                            model,
                            &pmeta,
                        );
                        cached_prefix_rows.push(CachedSessionRow {
                            prompt_id: prompt_id.to_string(),
                            weak_arc: messages[diff].weak_arc(),
                            digest,
                        });
                        diff += 1;
                        continue;
                    }
                }
                stale = true;
                break;
            }
            if !stale && db_count > diff {
                stale = true;
            }
            has_stale_tail = stale;
            diff
        };

        if exists && has_stale_tail {
            tx.prepare_cached(
                "DELETE FROM session_messages WHERE session_id = ?1 AND msg_index >= ?2",
            )?
            .execute(rusqlite::params![id, first_diff as i64])?;
        }

        if first_diff < messages.len() {
            let mut insert_stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO session_messages \
                 (session_id, prompt_id, msg_index, role, content, tool_calls, tool_call_id, name, model, metadata, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?;
            for (offset, item) in messages[first_diff..].iter().enumerate() {
                let global_idx = first_diff + offset;
                let prompt_id = resolved_prompt_ids[msg_prompt_idx[global_idx]].as_str();
                let msg = item.as_message();
                let role = msg.role.to_string();
                let content = msg.content.as_deref().unwrap_or("");
                let tool_calls = if msg.tool_calls.is_none() {
                    std::borrow::Cow::Borrowed("null")
                } else {
                    std::borrow::Cow::Owned(
                        serde_json::to_string(&msg.tool_calls).unwrap_or_else(|_| "[]".to_string()),
                    )
                };
                let tool_call_id = msg.tool_call_id.as_deref().unwrap_or("");
                let name = msg.name.as_deref().unwrap_or("");
                let model = msg.model.as_deref().unwrap_or("");
                let metadata = if msg.metadata.is_none()
                    && msg.reasoning.as_ref().is_none_or(|r| r.is_empty())
                    && msg.images.as_ref().is_none_or(|imgs| imgs.is_empty())
                {
                    std::borrow::Cow::Borrowed("null")
                } else {
                    std::borrow::Cow::Owned(
                        serde_json::to_string(&merge_ephemeral_into_metadata(msg))
                            .unwrap_or_else(|_| "{}".to_string()),
                    )
                };
                insert_stmt.execute(rusqlite::params![
                    id,
                    prompt_id,
                    global_idx as i64,
                    role,
                    content,
                    tool_calls.as_ref(),
                    tool_call_id,
                    name,
                    model,
                    metadata.as_ref(),
                    now
                ])?;
                let digest = compute_row_digest_from_cols(
                    prompt_id,
                    &role,
                    content,
                    &tool_calls,
                    tool_call_id,
                    name,
                    model,
                    &metadata,
                );
                cached_prefix_rows.push(CachedSessionRow {
                    prompt_id: prompt_id.to_string(),
                    weak_arc: item.weak_arc(),
                    digest,
                });
            }
        }

        if !mark_ended && let Some(prompt_id) = binding_prompt_id {
            tx.execute(
                "UPDATE prompts SET status = 'running', ended_at = NULL WHERE id = ?1",
                rusqlite::params![prompt_id],
            )?;
        }

        if let Some((checkpoint_model_id, model_window, precomputed_sha256)) =
            model_window_checkpoint
        {
            let source_prefix_sha256 = match precomputed_sha256 {
                Some(h) if !h.is_empty() => std::borrow::Cow::Borrowed(h),
                _ => std::borrow::Cow::Owned(Self::transcript_prefix_sha256_items(messages)?),
            };
            let messages_json = serde_json::to_string(&SnapshotMessagesRef(model_window))?;
            tx.execute(
                "INSERT INTO session_model_windows
                    (session_id, source_message_count, source_prefix_sha256, model_id, messages_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(session_id) DO UPDATE SET
                    source_message_count = excluded.source_message_count,
                    source_prefix_sha256 = excluded.source_prefix_sha256,
                    model_id = excluded.model_id,
                    messages_json = excluded.messages_json,
                    updated_at = excluded.updated_at",
                rusqlite::params![
                    id,
                    messages.len() as i64,
                    source_prefix_sha256.as_ref(),
                    checkpoint_model_id,
                    messages_json,
                    now,
                ],
            )?;
        }

        let new_max_row_id: i64 = if cached_prefix_rows.is_empty() {
            0
        } else if first_diff == messages.len() && !has_stale_tail {
            db_max_row_id
        } else {
            tx.prepare_cached(
                "SELECT COALESCE(MAX(id), 0) FROM session_messages WHERE session_id = ?1",
            )?
            .query_row(rusqlite::params![id], |row| row.get(0))?
        };

        // Commit the transaction. If we crash before this point, everything
        // is rolled back automatically by SQLite (WAL mode).
        tx.commit()?;

        // Update bounded in-memory prefix cache only after commit succeeds.
        if cached_prefix_rows.len() == messages.len() {
            self.prefix_cache.lock().put(
                id.clone(),
                CachedSessionPrefix {
                    data_version,
                    db_max_row_id: new_max_row_id,
                    rows: cached_prefix_rows,
                    last_used: 0,
                },
            );
        } else {
            self.prefix_cache.lock().invalidate(&id);
        }

        Ok(id)
    }

    /// Split a flat message list into prompt index ranges.
    /// Each group starts with a User message and includes all subsequent
    /// messages until the next User (or end of list).
    fn split_into_prompt_ranges<M: SessionMsgRef>(messages: &[M]) -> Vec<std::ops::Range<usize>> {
        let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
        let mut start = 0usize;

        for (idx, item) in messages.iter().enumerate() {
            if item.as_message().role == crate::types::Role::User && idx > start {
                ranges.push(start..idx);
                start = idx;
            }
        }
        if start < messages.len() {
            ranges.push(start..messages.len());
        }

        ranges
    }

    fn split_into_prompts(messages: &[Message]) -> Vec<Vec<&Message>> {
        Self::split_into_prompt_ranges(messages)
            .into_iter()
            .map(|r| messages[r].iter().collect())
            .collect()
    }

    // ── List ────────────────────────────────────────────────────────

    /// List all sessions, newest first.
    /// `include_archived`: if false, skips archived sessions.
    /// Always excludes `session_type='subagent'` child transcripts.
    pub fn list(&self, include_archived: bool) -> Result<Vec<SessionMeta>> {
        let db = self.storage.read_conn();
        let sql = if include_archived {
            format!(
                "{META_SELECT} WHERE COALESCE(session_type, 'main') != 'subagent' \
                 ORDER BY updated_at DESC LIMIT 100"
            )
        } else {
            format!(
                "{META_SELECT} WHERE archived = 0 AND COALESCE(session_type, 'main') != 'subagent' \
                 ORDER BY updated_at DESC LIMIT 100"
            )
        };

        let mut stmt = db.prepare(&sql)?;
        let rows = stmt.query_map([], |row| row_to_meta(row))?;

        let mut sessions = Vec::new();
        for row in rows {
            sessions.push(row?);
        }
        Ok(sessions)
    }

    /// Search sessions by title or summary keyword.
    /// Excludes child `session_type='subagent'` rows.
    pub fn search(&self, keyword: &str, limit: usize) -> Result<Vec<SessionMeta>> {
        let db = self.storage.read_conn();
        let pattern = format!("%{}%", keyword);
        let sql = format!(
            "{META_SELECT} WHERE (title LIKE ?1 OR summary LIKE ?1) \
             AND COALESCE(session_type, 'main') != 'subagent' \
             ORDER BY updated_at DESC LIMIT ?2"
        );
        let mut stmt = db.prepare(&sql)?;

        let rows = stmt.query_map(rusqlite::params![pattern, limit as i64], |row| {
            row_to_meta(row)
        })?;

        let mut sessions = Vec::new();
        for row in rows {
            sessions.push(row?);
        }
        Ok(sessions)
    }

    /// Get a single session's metadata (without messages).
    pub fn get_meta(&self, session_id: &str) -> Result<Option<SessionMeta>> {
        let db = self.storage.read_conn();
        let sql = format!("{META_SELECT} WHERE id = ?1");
        let mut stmt = db.prepare(&sql)?;

        let mut rows = stmt.query_map(rusqlite::params![session_id], |row| row_to_meta(row))?;

        match rows.next() {
            Some(Ok(meta)) => Ok(Some(meta)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    /// Get the project ID associated with a session.
    pub fn get_project_id(&self, session_id: &str) -> Result<Option<String>> {
        let db = self.storage.read_conn();
        let mut stmt = db.prepare("SELECT project_id FROM sessions WHERE id = ?1")?;
        let mut rows =
            stmt.query_map(rusqlite::params![session_id], |row| row.get::<_, String>(0))?;
        match rows.next() {
            Some(Ok(proj_id)) => Ok(Some(proj_id)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    /// Load a session's messages and prompts for resume.
    pub fn resume(&self, session_id: &str) -> Result<Option<Session>> {
        // A runtime snapshot is newer and more authoritative than any UI
        // projection in SQLite. Promote it before reading the session.
        self.commit_snapshot(session_id)?;
        let meta = match self.get_meta(session_id)? {
            Some(m) => m,
            None => return Ok(None),
        };

        let (messages, prompts) = {
            let db = self.storage.read_conn();

            // Load messages with prompt_id using cached statement & single-pass JSON parsing.
            let mut stmt = db.prepare_cached(
                "SELECT role, content, tool_calls, tool_call_id, name, model, msg_index, prompt_id, metadata \
                 FROM session_messages WHERE session_id = ?1 ORDER BY msg_index ASC",
            )?;

            let rows = stmt.query_map(rusqlite::params![session_id], |row| {
                let role_str: String = row.get(0)?;
                let content: String = row.get(1)?;
                let tool_calls_json: String = row.get(2)?;
                let tool_call_id: String = row.get(3)?;
                let name: String = row.get(4)?;
                let model: String = row.get(5)?;
                let idx: i64 = row.get(6)?;
                let prompt_id: String = row.get(7)?;
                let metadata_json: String = row.get(8)?;

                // Fast-skip trivial empty tool_calls without touching serde_json;
                // deserialize directly into Vec<ToolCall> (no intermediate Value tree).
                let tool_calls: Option<Vec<crate::types::ToolCall>> = {
                    let trimmed = tool_calls_json.trim();
                    if trimmed.is_empty() || trimmed == "null" || trimmed == "[]" {
                        None
                    } else {
                        serde_json::from_str::<Vec<crate::types::ToolCall>>(trimmed)
                            .ok()
                            .filter(|v| !v.is_empty())
                    }
                };

                // Fast-skip trivial empty metadata for ~95% of messages.
                let metadata: Option<serde_json::Value> = {
                    let trimmed = metadata_json.trim();
                    if trimmed.is_empty() || trimmed == "null" || trimmed == "{}" {
                        None
                    } else {
                        serde_json::from_str::<serde_json::Value>(trimmed)
                            .ok()
                            .filter(|value| !value.is_null())
                    }
                };

                let (metadata, reasoning, images) = if metadata.is_some() {
                    split_ephemeral_from_metadata(metadata)
                } else {
                    (None, None, None)
                };

                Ok((
                    idx,
                    Message {
                        role: crate::types::Role::from_str(&role_str),
                        content: if content.is_empty() {
                            None
                        } else {
                            Some(content)
                        },
                        tool_calls,
                        tool_call_id: if tool_call_id.is_empty() {
                            None
                        } else {
                            Some(tool_call_id)
                        },
                        name: if name.is_empty() { None } else { Some(name) },
                        model: if model.is_empty() { None } else { Some(model) },
                        metadata,
                        reasoning,
                        images,
                    },
                    prompt_id,
                ))
            })?;

            let mut messages_by_prompt: std::collections::HashMap<String, Vec<(i64, Message)>> =
                std::collections::HashMap::new();
            let mut legacy_messages = Vec::new();
            for row in rows {
                let (idx, msg, pid) = row?;
                if !pid.is_empty() {
                    messages_by_prompt.entry(pid).or_default().push((idx, msg));
                } else {
                    legacy_messages.push((idx, msg));
                }
            }

            // Load prompts
            let mut prompt_stmt = db.prepare_cached(
                "SELECT id, session_id, turn_index, model, status, token_usage, \
                 started_at, ended_at, created_at FROM prompts WHERE session_id = ?1 ORDER BY turn_index ASC",
            )?;
            let prompt_rows = prompt_stmt.query_map(rusqlite::params![session_id], |row| {
                let token_str: String = row.get(5)?;
                Ok(Prompt {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    turn_index: row.get::<_, i64>(2)? as u32,
                    model: row.get(3)?,
                    status: row.get(4)?,
                    token_usage: serde_json::from_str(&token_str).unwrap_or(serde_json::json!({})),
                    started_at: row.get(6)?,
                    ended_at: row.get(7)?,
                    created_at: row.get(8)?,
                    messages: Vec::new(), // populated below
                })
            })?;
            let mut prompts: Vec<Prompt> = Vec::new();
            for row in prompt_rows {
                let mut prompt = row?;
                if let Some(mut msgs) = messages_by_prompt.remove(&prompt.id) {
                    msgs.sort_by_key(|(idx, _)| *idx);
                    let cleaned_msgs: Vec<Message> = msgs.into_iter().map(|(_, m)| m).collect();

                    prompt.messages = cleaned_msgs;
                }
                prompts.push(prompt);
            }

            // Reconstruct clean flat history list from cleaned prompts
            let mut flat_messages = Vec::new();
            for p in &prompts {
                let mut history_messages = p.messages.clone();
                // Preserve the canonical prompt projection for inspection, but
                // sanitize an interrupted tail before it is sent to a provider.
                if p.status != "completed" {
                    sanitize_interrupted_history(&mut history_messages);
                }
                flat_messages.extend(history_messages);
            }
            if !legacy_messages.is_empty() {
                legacy_messages.sort_by_key(|(idx, _)| *idx);
                flat_messages.extend(legacy_messages.into_iter().map(|(_, m)| m));
            }

            // If no prompts exist (legacy data), build them by scanning User boundaries
            if prompts.is_empty() && !flat_messages.is_empty() {
                let groups = Self::split_into_prompts(&flat_messages);
                for (idx, group) in groups.iter().enumerate() {
                    let model = group.iter().find_map(|m| m.model.as_deref()).unwrap_or("");
                    prompts.push(Prompt {
                        id: format!("legacy-prompt-{}", idx),
                        session_id: session_id.to_string(),
                        turn_index: idx as u32,
                        model: model.to_string(),
                        status: "completed".to_string(),
                        token_usage: serde_json::json!({}),
                        started_at: None,
                        ended_at: None,
                        created_at: String::new(),
                        messages: group.iter().map(|m| (*m).clone()).collect(),
                    });
                }
            }

            (flat_messages, prompts)
        }; // db lock released here

        Ok(Some(Session {
            meta,
            messages,
            prompts,
        }))
    }

    // ── Update metadata ─────────────────────────────────────────────

    /// Save timing data for a session.
    pub fn save_timing(
        &self,
        session_id: &str,
        process_time_ms: u64,
        thought_time_ms: u64,
    ) -> Result<()> {
        let db = self.storage.conn();
        let now = Utc::now().to_rfc3339();
        db.execute(
            "UPDATE sessions SET process_time_ms = ?1, thought_time_ms = ?2, updated_at = ?3 WHERE id = ?4",
            rusqlite::params![process_time_ms as i64, thought_time_ms as i64, now, session_id],
        )?;
        Ok(())
    }

    /// Rename a session.
    pub fn rename(&self, session_id: &str, new_title: &str) -> Result<bool> {
        let db = self.storage.conn();
        let now = Utc::now().to_rfc3339();
        let changed = db.execute(
            "UPDATE sessions SET title = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![new_title, now, session_id],
        )?;
        Ok(changed > 0)
    }

    /// Set the summary for a session (typically LLM-generated).
    pub fn set_summary(&self, session_id: &str, summary: &str) -> Result<bool> {
        let db = self.storage.conn();
        let now = Utc::now().to_rfc3339();
        let changed = db.execute(
            "UPDATE sessions SET summary = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![summary, now, session_id],
        )?;
        Ok(changed > 0)
    }

    /// Pin or unpin a session in the sidebar.
    pub fn set_pinned(&self, session_id: &str, pinned: bool) -> Result<bool> {
        let db = self.storage.conn();
        let now = Utc::now().to_rfc3339();
        let pinned_at = if pinned { now.as_str() } else { "" };
        let changed = db.execute(
            "UPDATE sessions SET pinned = ?1, pinned_at = ?2, updated_at = ?3 WHERE id = ?4",
            rusqlite::params![if pinned { 1 } else { 0 }, pinned_at, now, session_id],
        )?;
        Ok(changed > 0)
    }

    /// Pin a session-level goal (replaces any previous goal; resets completed).
    pub fn set_pinned_goal(&self, session_id: &str, goal: &str) -> Result<bool> {
        let db = self.storage.conn();
        let now = Utc::now().to_rfc3339();
        let changed = db.execute(
            "UPDATE sessions SET pinned_goal = ?1, goal_completed = 0, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![goal, now, session_id],
        )?;
        Ok(changed > 0)
    }

    /// Clear the session-level pinned goal.
    pub fn clear_pinned_goal(&self, session_id: &str) -> Result<bool> {
        let db = self.storage.conn();
        let now = Utc::now().to_rfc3339();
        let changed = db.execute(
            "UPDATE sessions SET pinned_goal = '', goal_completed = 0, updated_at = ?1 WHERE id = ?2",
            rusqlite::params![now, session_id],
        )?;
        Ok(changed > 0)
    }

    /// Mark the session-level goal as completed (or not).
    pub fn set_goal_completed(&self, session_id: &str, completed: bool) -> Result<bool> {
        let db = self.storage.conn();
        let now = Utc::now().to_rfc3339();
        let changed = db.execute(
            "UPDATE sessions SET goal_completed = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![if completed { 1 } else { 0 }, now, session_id],
        )?;
        Ok(changed > 0)
    }

    /// Read persisted requested skill names for `session_id` (empty if none / missing).
    pub fn get_active_skills(&self, session_id: &str) -> Result<Vec<String>> {
        let db = self.storage.conn();
        let raw: Option<String> = db
            .query_row(
                "SELECT COALESCE(active_skills, '[]') FROM sessions WHERE id = ?1",
                rusqlite::params![session_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(raw
            .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
            .unwrap_or_default())
    }

    /// Persist explicitly requested skill names for `session_id` so resuming
    /// the session after restart restores the same active skill set.
    pub fn set_active_skills(&self, session_id: &str, skills: &[String]) -> Result<bool> {
        let db = self.storage.conn();
        let json = serde_json::to_string(skills)?;
        let now = Utc::now().to_rfc3339();
        let changed = db.execute(
            "UPDATE sessions SET active_skills = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![json, now, session_id],
        )?;
        Ok(changed > 0)
    }

    /// Add tags to a session.
    pub fn add_tags(&self, session_id: &str, new_tags: &[&str]) -> Result<bool> {
        let db = self.storage.conn();
        let mut stmt = db.prepare("SELECT tags FROM sessions WHERE id = ?1")?;
        let tags_str: String = stmt.query_row(rusqlite::params![session_id], |row| row.get(0))?;
        let mut tags: Vec<String> = serde_json::from_str(&tags_str).unwrap_or_default();
        for tag in new_tags {
            let t = tag.to_string();
            if !tags.contains(&t) {
                tags.push(t);
            }
        }
        let updated = serde_json::to_string(&tags)?;
        let now = Utc::now().to_rfc3339();
        let changed = db.execute(
            "UPDATE sessions SET tags = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![updated, now, session_id],
        )?;
        Ok(changed > 0)
    }

    // ── Delete / Archive ────────────────────────────────────────────

    /// Archive a session (soft delete).
    pub fn archive(&self, session_id: &str) -> Result<bool> {
        let db = self.storage.conn();
        let now = Utc::now().to_rfc3339();
        let changed = db.execute(
            "UPDATE sessions SET archived = 1, updated_at = ?1 WHERE id = ?2",
            rusqlite::params![now, session_id],
        )?;
        Ok(changed > 0)
    }

    /// Unarchive a session.
    pub fn unarchive(&self, session_id: &str) -> Result<bool> {
        let db = self.storage.conn();
        let now = Utc::now().to_rfc3339();
        let changed = db.execute(
            "UPDATE sessions SET archived = 0, updated_at = ?1 WHERE id = ?2",
            rusqlite::params![now, session_id],
        )?;
        Ok(changed > 0)
    }

    /// Permanently delete a session and all its associated data (messages, recall memory, summaries, runs, agent history, subagent sessions, and files).
    pub fn delete(&self, session_id: &str) -> Result<bool> {
        self.delete_returning_recall_ids(session_id)
            .map(|(deleted, _)| deleted)
    }

    /// Like [`Self::delete`], also returning the IDs of every deleted `recall_memory`
    /// row (including child sessions) so callers holding a `MemoryManager` can
    /// immediately evict them from in-memory BM25 / HNSW indexes.
    pub fn delete_returning_recall_ids(&self, session_id: &str) -> Result<(bool, Vec<String>)> {
        // 1. Find child sessions. Drop the lock before recursing —
        //    parking_lot::Mutex is NOT reentrant, so holding it while
        //    calling self.delete() would deadlock.
        let child_ids: Vec<String> = {
            let db = self.storage.conn();
            let mut stmt = db.prepare("SELECT id FROM sessions WHERE parent_session_id = ?1")?;
            stmt.query_map(rusqlite::params![session_id], |row| row.get(0))?
                .filter_map(|r| r.ok())
                .collect()
        }; // lock released here

        // Recurse into children (each gets its own transaction)
        let mut evicted_recall_ids = Vec::new();
        for child_id in &child_ids {
            if let Ok((_, child_recall_ids)) = self.delete_returning_recall_ids(child_id) {
                evicted_recall_ids.extend(child_recall_ids);
            }
        }

        // Capture isolation metadata before deleting the session row so we can
        // cleanly tear down any git worktree / branch or CoW snapshot afterwards.
        let isolation_meta: Option<(String, String, String, String)> = {
            let db = self.storage.read_conn();
            db.query_row(
                "SELECT COALESCE(isolation_kind, 'none'), COALESCE(cwd, ''), \
                        COALESCE(worktree_branch, ''), COALESCE(source_project_path, '') \
                 FROM sessions WHERE id = ?1",
                rusqlite::params![session_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?
        };

        // 2. Delete all DB data for this session in a single transaction
        let _reflection_guard = crate::memory::reflection::reflection_persistence_guard();
        let reflected_facts: Vec<String> = {
            let db = self.storage.conn();
            let mut stmt = db.prepare(
                "SELECT f.content FROM reflection_facts f \
                 WHERE f.agverse_owned = 1 \
                   AND EXISTS (SELECT 1 FROM reflection_fact_sources s WHERE s.fact_key = f.fact_key AND s.session_id = ?1) \
                   AND NOT EXISTS (SELECT 1 FROM reflection_fact_sources s WHERE s.fact_key = f.fact_key AND s.session_id != ?1)",
            )?;
            stmt.query_map(rusqlite::params![session_id], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut agverse_edit = crate::memory::reflection::remove_facts_from_agverse(
            self.storage.clone(),
            &reflected_facts,
        )?;
        let mut db = self.storage.conn();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        {
            let mut stmt = tx.prepare("SELECT id FROM recall_memory WHERE session_id = ?1")?;
            let rows = stmt.query_map(rusqlite::params![session_id], |row| row.get::<_, String>(0))?;
            for id in rows.flatten() {
                evicted_recall_ids.push(id);
            }
        }
        tx.execute(
            "INSERT INTO deleted_reflection_sessions(session_id, deleted_at) VALUES (?1, ?2) \
             ON CONFLICT(session_id) DO UPDATE SET deleted_at = excluded.deleted_at",
            rusqlite::params![session_id, Utc::now().to_rfc3339()],
        )?;
        tx.execute(
            "DELETE FROM reflection_fact_sources WHERE session_id = ?1",
            rusqlite::params![session_id],
        )?;
        tx.execute(
            "DELETE FROM archival_memory WHERE id IN \
             (SELECT f.archival_id FROM reflection_facts f \
              WHERE NOT EXISTS (SELECT 1 FROM reflection_fact_sources s WHERE s.fact_key = f.fact_key))",
            [],
        )?;
        tx.execute(
            "DELETE FROM reflection_facts WHERE NOT EXISTS \
             (SELECT 1 FROM reflection_fact_sources s WHERE s.fact_key = reflection_facts.fact_key)",
            [],
        )?;
        tx.execute(
            "DELETE FROM reflection_state WHERE session_id = ?1",
            rusqlite::params![session_id],
        )?;

        tx.execute(
            "DELETE FROM recall_memory WHERE session_id = ?1",
            rusqlite::params![session_id],
        )?;
        tx.execute(
            "DELETE FROM conversation_summaries WHERE session_id = ?1",
            rusqlite::params![session_id],
        )?;
        tx.execute(
            "DELETE FROM agent_history WHERE session_id = ?1",
            rusqlite::params![session_id],
        )?;
        tx.execute(
            "DELETE FROM workflow_runs WHERE session_id = ?1",
            rusqlite::params![session_id],
        )?;
        tx.execute(
            "DELETE FROM cronjob_runs WHERE session_id = ?1",
            rusqlite::params![session_id],
        )?;
        tx.execute(
            "DELETE FROM session_artifacts WHERE session_id = ?1",
            rusqlite::params![session_id],
        )?;
        tx.execute(
            "DELETE FROM prompts WHERE session_id = ?1",
            rusqlite::params![session_id],
        )?;
        tx.execute(
            "DELETE FROM session_messages WHERE session_id = ?1",
            rusqlite::params![session_id],
        )?;

        let changed = tx.execute(
            "DELETE FROM sessions WHERE id = ?1",
            rusqlite::params![session_id],
        )?;

        if let Some(operation_id) = agverse_edit.id() {
            tx.execute(
                "UPDATE reflection_file_operations SET state = 'committed' WHERE id = ?1",
                [operation_id],
            )?;
        }

        tx.commit()?;
        agverse_edit.finish();
        self.prefix_cache.lock().invalidate(session_id);

        // 3. Clean up isolated workspace (git worktree + branch or CoW clone) first,
        //    then remove the session directory from the filesystem (best-effort).
        if let Some((kind_str, cwd, branch, source_project)) = isolation_meta {
            let kind = crate::workspace_isolation::IsolationKind::parse(&kind_str);
            let meta_dir = crate::paths::session_worktree_meta_dir(session_id);
            if kind != crate::workspace_isolation::IsolationKind::None || meta_dir.exists() {
                let workspace_path = if !cwd.is_empty() {
                    std::path::PathBuf::from(&cwd)
                } else {
                    crate::paths::session_worktree_dir(session_id)
                };
                crate::workspace_isolation::cleanup_isolated_workspace(
                    kind,
                    (!source_project.is_empty()).then_some(source_project.as_str()),
                    &workspace_path,
                    &meta_dir,
                    (!branch.is_empty()).then_some(branch.as_str()),
                    session_id,
                );
            }
        }
        let session_dir = crate::paths::session_dir(session_id);
        if session_dir.exists() {
            if let Err(e) = std::fs::remove_dir_all(&session_dir) {
                tracing::warn!(path = %session_dir.display(), error = %e, "Failed to delete session directory");
            }
        }

        Ok((changed > 0, evicted_recall_ids))
    }

    // ── Workspace isolation & Session artifacts ─────────────────────

    /// Persist workspace isolation metadata (`direct` vs `isolated`, worktree
    /// branch, base commit, source project root) on a session.
    pub fn set_workspace_isolation(
        &self,
        session_id: &str,
        workspace_mode: crate::workspace_isolation::SessionWorkspaceMode,
        isolation_kind: crate::workspace_isolation::IsolationKind,
        worktree_branch: Option<&str>,
        base_commit: Option<&str>,
        source_project_path: Option<&str>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let db = self.storage.conn();
        db.execute(
            "UPDATE sessions \
             SET workspace_mode = ?1, isolation_kind = ?2, worktree_branch = ?3, \
                 base_commit = ?4, source_project_path = ?5, updated_at = ?6 \
             WHERE id = ?7",
            rusqlite::params![
                workspace_mode.as_str(),
                isolation_kind.as_str(),
                worktree_branch.unwrap_or(""),
                base_commit.unwrap_or(""),
                source_project_path.unwrap_or(""),
                now,
                session_id,
            ],
        )?;
        Ok(())
    }

    /// List file changes (added / modified / deleted) inside an isolated session
    /// workspace relative to its base commit or CoW baseline.
    pub fn get_workspace_changes(
        &self,
        session_id: &str,
    ) -> Result<Vec<crate::workspace_isolation::WorkspaceDiffEntry>> {
        let meta = self
            .get_meta(session_id)?
            .ok_or_else(|| anyhow::anyhow!("session '{session_id}' not found"))?;
        if crate::workspace_isolation::SessionWorkspaceMode::parse(&meta.workspace_mode)
            != crate::workspace_isolation::SessionWorkspaceMode::Isolated
        {
            return Ok(Vec::new());
        }
        let kind = crate::workspace_isolation::IsolationKind::parse(&meta.isolation_kind);
        let workspace = std::path::PathBuf::from(&meta.cwd);
        let meta_dir = crate::paths::session_worktree_meta_dir(session_id);
        let base_override = (!meta.base_commit.is_empty()).then_some(meta.base_commit.as_str());
        crate::workspace_isolation::list_workspace_changes(kind, &workspace, &meta_dir, base_override)
    }

    /// Apply changes from an isolated session workspace back onto its source
    /// project working tree.
    pub fn apply_workspace_changes_back(
        &self,
        session_id: &str,
    ) -> Result<crate::workspace_isolation::ApplyBackReport> {
        let meta = self
            .get_meta(session_id)?
            .ok_or_else(|| anyhow::anyhow!("session '{session_id}' not found"))?;
        if crate::workspace_isolation::SessionWorkspaceMode::parse(&meta.workspace_mode)
            != crate::workspace_isolation::SessionWorkspaceMode::Isolated
        {
            anyhow::bail!("session is running directly in the project directory; nothing to apply back");
        }
        let source_root = if !meta.source_project_path.is_empty() {
            meta.source_project_path.clone()
        } else {
            let db = self.storage.read_conn();
            let project_path: Option<String> = db
                .query_row(
                    "SELECT p.path FROM sessions s JOIN projects p ON p.id = s.project_id WHERE s.id = ?1",
                    rusqlite::params![session_id],
                    |row| row.get(0),
                )
                .optional()?;
            project_path.ok_or_else(|| {
                anyhow::anyhow!("isolated session has no linked source project directory")
            })?
        };
        let kind = crate::workspace_isolation::IsolationKind::parse(&meta.isolation_kind);
        let workspace = std::path::PathBuf::from(&meta.cwd);
        let meta_dir = crate::paths::session_worktree_meta_dir(session_id);
        let base_override = (!meta.base_commit.is_empty()).then_some(meta.base_commit.as_str());
        crate::workspace_isolation::apply_workspace_changes_back(
            kind,
            &workspace,
            &meta_dir,
            std::path::Path::new(&source_root),
            base_override,
        )
    }

    /// Upsert an artifact record into `session_artifacts` (keyed by `(session_id, path)`).
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_artifact(
        &self,
        session_id: &str,
        prompt_id: Option<&str>,
        name: &str,
        path: &std::path::Path,
        relative_path: &str,
        source_tool: &str,
        size_bytes: u64,
    ) -> Result<SessionArtifact> {
        let now = Utc::now().to_rfc3339();
        let id = uuid::Uuid::new_v4().to_string();
        let kind = classify_artifact_kind(path);
        let path_str = path.to_string_lossy().to_string();
        let prompt_str = prompt_id.unwrap_or("");

        let db = self.storage.conn();
        db.execute(
            "INSERT INTO session_artifacts \
             (id, session_id, prompt_id, kind, name, path, relative_path, source_tool, size_bytes, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10) \
             ON CONFLICT(session_id, path) DO UPDATE SET \
                prompt_id = excluded.prompt_id, \
                kind = excluded.kind, \
                name = excluded.name, \
                relative_path = excluded.relative_path, \
                source_tool = excluded.source_tool, \
                size_bytes = excluded.size_bytes, \
                updated_at = excluded.updated_at",
            rusqlite::params![
                id,
                session_id,
                prompt_str,
                kind,
                name,
                path_str,
                relative_path,
                source_tool,
                size_bytes as i64,
                now,
            ],
        )?;

        let row = db.query_row(
            "SELECT id, session_id, prompt_id, kind, name, path, relative_path, source_tool, size_bytes, created_at, updated_at \
             FROM session_artifacts WHERE session_id = ?1 AND path = ?2",
            rusqlite::params![session_id, path_str],
            |row| {
                Ok(SessionArtifact {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    prompt_id: row.get(2)?,
                    kind: row.get(3)?,
                    name: row.get(4)?,
                    path: row.get(5)?,
                    relative_path: row.get(6)?,
                    source_tool: row.get(7)?,
                    size_bytes: row.get::<_, i64>(8)? as u64,
                    created_at: row.get(9)?,
                    updated_at: row.get(10)?,
                })
            },
        )?;
        Ok(row)
    }

    /// List all existing artifacts for `session_id`, merging indexed DB rows
    /// with live files discovered under `~/.agverse/sessions/<sid>/artifacts/`
    /// (so script/shell-generated deliverables are surfaced automatically) and
    /// any legacy per-prompt planning artifacts.
    pub fn list_artifacts(&self, session_id: &str) -> Result<Vec<SessionArtifact>> {
        let db_rows: Vec<SessionArtifact> = {
            let db = self.storage.read_conn();
            let mut stmt = db.prepare(
                "SELECT id, session_id, prompt_id, kind, name, path, relative_path, source_tool, size_bytes, created_at, updated_at \
                 FROM session_artifacts WHERE session_id = ?1 ORDER BY updated_at DESC",
            )?;
            let rows = stmt.query_map(rusqlite::params![session_id], |row| {
                Ok(SessionArtifact {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    prompt_id: row.get(2)?,
                    kind: row.get(3)?,
                    name: row.get(4)?,
                    path: row.get(5)?,
                    relative_path: row.get(6)?,
                    source_tool: row.get(7)?,
                    size_bytes: row.get::<_, i64>(8)? as u64,
                    created_at: row.get(9)?,
                    updated_at: row.get(10)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        let mut by_path = std::collections::BTreeMap::<String, SessionArtifact>::new();
        for mut item in db_rows {
            let p = std::path::Path::new(&item.path);
            if let Ok(meta) = std::fs::metadata(p)
                && meta.is_file()
            {
                item.size_bytes = meta.len();
                by_path.insert(item.path.clone(), item);
            }
        }

        // Discover files under `~/.agverse/sessions/<sid>/artifacts/` (handles shell/python outputs).
        let artifacts_dir = crate::paths::session_artifacts_dir(session_id);
        if artifacts_dir.is_dir() {
            scan_session_artifacts_dir(session_id, &artifacts_dir, &artifacts_dir, &mut by_path, 200);
        }

        // Backward compatibility: discover legacy planning artifacts in `sessions/<sid>/<pid>/`.
        let session_root = crate::paths::session_dir(session_id);
        if session_root.is_dir()
            && let Ok(entries) = std::fs::read_dir(&session_root)
        {
            for entry in entries.flatten() {
                let dir_path = entry.path();
                if !dir_path.is_dir() {
                    continue;
                }
                let dir_name = entry.file_name();
                let dir_name = dir_name.to_string_lossy();
                if matches!(dir_name.as_ref(), "artifacts" | "tool_spills") {
                    continue;
                }
                for candidate_name in [
                    "plan.md",
                    "implementation_plan.md",
                    "walkthrough.md",
                    "task.md",
                ] {
                    let candidate = dir_path.join(candidate_name);
                    if let Ok(meta) = std::fs::metadata(&candidate)
                        && meta.is_file()
                    {
                        let abs = candidate.to_string_lossy().to_string();
                        by_path.entry(abs.clone()).or_insert_with(|| {
                            let ts = meta_modified_rfc3339(&meta);
                            SessionArtifact {
                                id: format!("legacy:{dir_name}:{candidate_name}"),
                                session_id: session_id.to_string(),
                                prompt_id: dir_name.to_string(),
                                kind: classify_artifact_kind(&candidate).to_string(),
                                name: candidate_name.to_string(),
                                path: abs,
                                relative_path: candidate_name.to_string(),
                                source_tool: "legacy".to_string(),
                                size_bytes: meta.len(),
                                created_at: ts.clone(),
                                updated_at: ts,
                            }
                        });
                    }
                }
            }
        }

        let mut list: Vec<SessionArtifact> = by_path.into_values().collect();
        list.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(list)
    }

    /// Resolve a user/UI file path within `session_id`:
    /// 1. Bare planning artifact names (`plan.md`, `implementation_plan.md`,
    ///    `walkthrough.md`, `task.md`) resolve to `sessions/<sid>/artifacts/<name>`
    ///    first, falling back to legacy prompt dirs, then `<session.cwd>/<name>`.
    /// 2. Absolute paths and `~/` paths are expanded directly.
    /// 3. Relative paths resolve against `session.cwd`.
    pub fn resolve_session_file_path(
        &self,
        session_id: &str,
        raw_path: &str,
    ) -> Result<std::path::PathBuf> {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            anyhow::bail!("empty file path");
        }
        let session_cwd = self
            .get_meta(session_id)?
            .map(|m| m.cwd)
            .filter(|c| !c.trim().is_empty());

        if crate::paths::is_planning_artifact_filename(trimmed) {
            let file_name = std::path::Path::new(trimmed)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(trimmed);
            let primary = crate::paths::session_artifacts_dir(session_id).join(file_name);
            if primary.is_file() {
                return Ok(primary);
            }
            if let Some(legacy) =
                crate::paths::find_legacy_prompt_artifact(session_id, None, file_name)
            {
                return Ok(legacy);
            }
            if let Some(ref cwd) = session_cwd {
                let in_cwd = std::path::PathBuf::from(cwd).join(file_name);
                if in_cwd.is_file() {
                    return Ok(in_cwd);
                }
            }
            return Ok(primary);
        }

        let expanded = if let Some(stripped) = trimmed.strip_prefix("~/") {
            let home = dirs::home_dir()
                .ok_or_else(|| anyhow::anyhow!("failed to resolve home directory"))?;
            home.join(stripped)
        } else {
            std::path::PathBuf::from(trimmed)
        };

        if expanded.is_absolute() {
            Ok(expanded)
        } else if let Some(cwd) = session_cwd {
            Ok(std::path::PathBuf::from(cwd).join(expanded))
        } else {
            Ok(expanded)
        }
    }

    /// Delete all archived sessions cleanly, cascading child sessions,
    /// `session_messages`, `recall_memory`, summaries, and session directories.
    pub fn purge_archived(&self) -> Result<usize> {
        let archived_ids: Vec<String> = {
            let db = self.storage.conn();
            let mut stmt = db.prepare("SELECT id FROM sessions WHERE archived = 1")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut deleted = 0usize;
        for id in archived_ids {
            if self.delete(&id)? {
                deleted += 1;
            }
        }
        Ok(deleted)
    }

    // ── Stats ───────────────────────────────────────────────────────

    /// Total counts.
    pub fn count(&self) -> Result<SessionCounts> {
        let db = self.storage.read_conn();
        let total: i64 = db
            .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
            .unwrap_or(0);
        let archived: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE archived = 1",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);
        Ok(SessionCounts {
            total: total as usize,
            active: (total - archived) as usize,
            archived: archived as usize,
        })
    }

    // ── Helpers ─────────────────────────────────────────────────────

    /// Auto-generate a title from the first user message.
    fn auto_title_items<M: SessionMsgRef>(messages: &[M]) -> String {
        for item in messages {
            let msg = item.as_message();
            if msg.role == crate::types::Role::User
                && let Some(ref content) = msg.content
            {
                let trimmed = content.trim();
                // Take first line, max 80 chars
                let first_line = trimmed.lines().next().unwrap_or(trimmed);
                let title: String = first_line.chars().take(80).collect();
                if !title.is_empty() {
                    return title;
                }
            }
        }
        "Untitled".to_string()
    }
}

fn validate_transcript(messages: &[Message]) -> Result<()> {
    validate_transcript_items(messages)
}

fn validate_transcript_items<M: SessionMsgRef>(messages: &[M]) -> Result<()> {
    let mut declared = std::collections::HashSet::new();
    let mut completed = std::collections::HashSet::new();
    for item in messages {
        let message = item.as_message();
        if let Some(tool_calls) = &message.tool_calls {
            for call in tool_calls {
                if !declared.insert(call.id.as_str()) {
                    anyhow::bail!("duplicate tool call id '{}' in transcript", call.id);
                }
            }
        }
        if message.role == crate::types::Role::Tool {
            let id = message
                .tool_call_id
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("tool result is missing tool_call_id"))?;
            if !declared.contains(id) {
                anyhow::bail!("tool result references unknown call id '{id}'");
            }
            if !completed.insert(id) {
                anyhow::bail!("duplicate tool result for call id '{id}'");
            }
        }
    }
    Ok(())
}

// ── Helper for Role deserialization ──────────────────────────────────

/// Extension trait for Role deserialization from strings.
trait RoleExt {
    fn from_str(s: &str) -> Self;
}

impl RoleExt for crate::types::Role {
    fn from_str(s: &str) -> Self {
        match s {
            "system" => crate::types::Role::System,
            "assistant" => crate::types::Role::Assistant,
            "tool" => crate::types::Role::Tool,
            _ => crate::types::Role::User,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SessionCounts {
    pub total: usize,
    pub active: usize,
    pub archived: usize,
}

fn meta_modified_rfc3339(meta: &std::fs::Metadata) -> String {
    meta.modified()
        .ok()
        .map(|ts| chrono::DateTime::<Utc>::from(ts).to_rfc3339())
        .unwrap_or_else(|| Utc::now().to_rfc3339())
}

fn scan_session_artifacts_dir(
    session_id: &str,
    root: &std::path::Path,
    dir: &std::path::Path,
    out: &mut std::collections::BTreeMap<String, SessionArtifact>,
    max_items: usize,
) {
    if out.len() >= max_items {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= max_items {
            break;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.file_type().is_dir() {
            scan_session_artifacts_dir(session_id, root, &path, out, max_items);
        } else if meta.file_type().is_file() {
            let abs = path.to_string_lossy().to_string();
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.entry(abs.clone()).or_insert_with(|| {
                let ts = meta_modified_rfc3339(&meta);
                SessionArtifact {
                    id: format!("disk:{rel}"),
                    session_id: session_id.to_string(),
                    prompt_id: String::new(),
                    kind: classify_artifact_kind(&path).to_string(),
                    name: name_str.to_string(),
                    path: abs,
                    relative_path: rel,
                    source_tool: "workspace".to_string(),
                    size_bytes: meta.len(),
                    created_at: ts.clone(),
                    updated_at: ts,
                }
            });
        }
    }
}

// ── Trait for subagent result compatibility ──────────────────────────

/// Trait for subagent result types that can be saved as sessions.
pub trait SubagentResultLike {
    fn summary_for_session(&self) -> String;
}

impl SubagentResultLike for crate::subagent::SubagentResult {
    fn summary_for_session(&self) -> String {
        format!(
            "[Subagent '{}'] iterations={} success={}\n{}",
            self.subagent_id, self.iterations_used, self.success, self.output
        )
    }
}

// ── Tests ────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Role;
    use tempfile::TempDir;

    fn make_manager() -> (SessionManager, TempDir) {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("test.db");
        let storage = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();
        (SessionManager::new(storage), dir)
    }

    fn make_messages() -> Vec<Message> {
        vec![
            Message {
                role: Role::User,
                content: Some("帮我修复权限系统的bug".to_string()),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                model: None,
                metadata: None,
                reasoning: None,
                images: None,
            },
            Message {
                role: Role::Assistant,
                content: Some("let me check".to_string()),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                model: None,
                metadata: None,
                reasoning: None,
                images: None,
            },
            Message {
                role: Role::Assistant,
                content: None,
                tool_calls: Some(vec![crate::types::ToolCall {
                    id: "call_1".to_string(),
                    call_type: "function".to_string(),
                    function: crate::types::FunctionCall {
                        name: "read_file".to_string(),
                        arguments: r#"{"path":"src/permission/mod.rs"}"#.to_string(),
                    },
                }]),
                tool_call_id: None,
                name: None,
                model: None,
                metadata: None,
                reasoning: None,
                images: None,
            },
            Message {
                role: Role::Tool,
                content: Some("pub struct PermissionPolicy {...}".to_string()),
                tool_calls: None,
                tool_call_id: Some("call_1".to_string()),
                name: Some("read_file".to_string()),
                model: None,
                metadata: None,
                reasoning: None,
                images: None,
            },
        ]
    }

    #[test]
    fn test_save_and_list() {
        let (mgr, _dir) = make_manager();
        let msgs = make_messages();
        let id = mgr.save(None, &msgs, "/home/project", "gpt-4o").unwrap();
        assert!(!id.is_empty());

        let sessions = mgr.list(false).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, id);
        assert_eq!(sessions[0].message_count, 4);
        assert_eq!(sessions[0].cwd, "/home/project");
        assert_eq!(sessions[0].model_used, "gpt-4o");
    }

    #[test]
    fn canonical_transcript_round_trip_preserves_provider_order() {
        let (mgr, _dir) = make_manager();
        let mut messages = make_messages();
        messages.push(Message::assistant_with_tools(
            "second tool",
            vec![crate::types::ToolCall {
                id: "call_2".into(),
                call_type: "function".into(),
                function: crate::types::FunctionCall {
                    name: "grep".into(),
                    arguments: r#"{"pattern":"PermissionDecision"}"#.into(),
                },
            }],
        ));
        messages.push(Message::tool(
            "call_2".into(),
            "matches".into(),
            Some("grep".into()),
        ));
        messages.push(Message::assistant("final answer"));

        let session_id = mgr.save(None, &messages, "/tmp", "test-model").unwrap();
        mgr.save_canonical_transcript(&session_id, &messages)
            .unwrap();
        let resumed = mgr.resume(&session_id).unwrap().unwrap();

        assert_eq!(
            serde_json::to_value(&resumed.messages).unwrap(),
            serde_json::to_value(&messages).unwrap(),
        );
    }

    #[test]
    fn subagent_session_persists_full_lineage() {
        let (mgr, _dir) = make_manager();
        let parent_id = mgr
            .save(None, &[Message::user("parent")], "/tmp", "m")
            .unwrap();
        let child_id = mgr
            .save_subagent_with_messages(
                "researcher",
                &[Message::user("child task"), Message::assistant("done")],
                Some(&parent_id),
                Some("parent-run"),
                Some("call-42"),
            )
            .unwrap();
        let lineage = mgr.subagent_lineage(&child_id).unwrap().unwrap();
        assert_eq!(lineage.parent_session_id, parent_id);
        assert_eq!(lineage.parent_run_id, "parent-run");
        assert_eq!(lineage.parent_call_id, "call-42");
        assert!(!lineage.child_run_id.is_empty());
    }

    #[test]
    fn retry_rewind_truncates_canonical_messages_at_prompt_boundary() {
        let (mgr, _dir) = make_manager();
        let messages = vec![
            Message::user("one"),
            Message::assistant("answer one"),
            Message::user("two"),
            Message::assistant("answer two"),
        ];
        let session_id = mgr.save(None, &messages, "/tmp", "m").unwrap();
        let resumed = mgr.resume(&session_id).unwrap().unwrap();
        let second_prompt_id = resumed.prompts[1].id.clone();

        mgr.truncate_before_prompt(&session_id, &second_prompt_id)
            .unwrap();
        let rewound = mgr.resume(&session_id).unwrap().unwrap();
        assert_eq!(rewound.messages.len(), 2);
        assert_eq!(rewound.messages[0].content.as_deref(), Some("one"));
        assert_eq!(rewound.messages[1].content.as_deref(), Some("answer one"));
    }

    #[test]
    fn save_for_prompt_keeps_precreated_prompt_id_as_rewind_key() {
        let (mgr, _dir) = make_manager();
        let session_id = mgr
            .save(
                None,
                &[Message::user("seed"), Message::assistant("ok")],
                "/tmp",
                "m",
            )
            .unwrap();
        let (prompt_id, turn) = mgr.create_prompt(&session_id, "m").unwrap();
        assert_eq!(turn, 1);

        let messages = vec![
            Message::user("seed"),
            Message::assistant("ok"),
            Message::user("weather?"),
        ];
        mgr.save_canonical_transcript_for_prompt(&session_id, &messages, &prompt_id)
            .unwrap();

        let resumed = mgr.resume(&session_id).unwrap().unwrap();
        assert_eq!(resumed.prompts.len(), 2);
        assert_eq!(resumed.prompts[1].id, prompt_id);
        assert_eq!(
            resumed.prompts[1].messages[0].content.as_deref(),
            Some("weather?")
        );

        // Rewind by the same id the frontend would hold after runIdSet.
        mgr.truncate_before_prompt(&session_id, &prompt_id).unwrap();
        let rewound = mgr.resume(&session_id).unwrap().unwrap();
        assert_eq!(rewound.messages.len(), 2);
        assert_eq!(rewound.messages[0].content.as_deref(), Some("seed"));
        assert!(!rewound.prompts.iter().any(|p| p.id == prompt_id));
    }

    #[test]
    fn test_create_prompt_bumps_session_updated_at() {
        let (mgr, _dir) = make_manager();
        let msgs = vec![Message::user("hello")];
        let session_id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();
        let before = mgr.get_meta(&session_id).unwrap().unwrap().updated_at;

        std::thread::sleep(std::time::Duration::from_millis(5));
        let (_prompt_id, _turn) = mgr.create_prompt(&session_id, "gpt-4o").unwrap();
        let after = mgr.get_meta(&session_id).unwrap().unwrap().updated_at;

        assert_ne!(before, after);
        assert!(after >= before);
    }

    #[test]
    fn test_auto_title_from_first_user_message() {
        let (mgr, _dir) = make_manager();
        let msgs = vec![
            Message::user("帮我修复权限系统的bug"),
            Message::assistant("好的"),
        ];
        let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();

        let meta = mgr.get_meta(&id).unwrap().unwrap();
        assert_eq!(meta.title, "帮我修复权限系统的bug");
    }

    #[test]
    fn test_auto_title_untitled_when_no_user_msg() {
        let (mgr, _dir) = make_manager();
        let msgs = vec![
            Message::system("system prompt"),
            Message::assistant("hello"),
        ];
        let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();
        let meta = mgr.get_meta(&id).unwrap().unwrap();
        assert_eq!(meta.title, "Untitled");
    }

    #[test]
    fn test_save_updates_existing() {
        let (mgr, _dir) = make_manager();

        // First save
        let msgs1 = vec![Message::user("hello")];
        let id = mgr.save(None, &msgs1, "/tmp", "gpt").unwrap();

        // Update with more messages
        let msgs2 = vec![Message::user("hello"), Message::assistant("hi there")];
        mgr.save(Some(&id), &msgs2, "/tmp", "gpt-4").unwrap();

        let meta = mgr.get_meta(&id).unwrap().unwrap();
        assert_eq!(meta.message_count, 2);
        assert_eq!(meta.model_used, "gpt-4");
    }

    #[test]
    fn test_resume_loads_all_messages() {
        let (mgr, _dir) = make_manager();
        let msgs = make_messages();
        let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();

        let session = mgr.resume(&id).unwrap().unwrap();
        assert_eq!(session.messages.len(), 4);
        assert_eq!(session.messages[0].role, Role::User);
        assert_eq!(
            session.messages[0].content.as_deref().unwrap(),
            "帮我修复权限系统的bug"
        );
        assert_eq!(session.messages[1].role, Role::Assistant);

        // Tool call message
        let tc = session.messages[2].tool_calls.as_ref().unwrap();
        assert_eq!(tc[0].function.name, "read_file");

        // Tool result message
        assert_eq!(session.messages[3].role, Role::Tool);
        assert_eq!(
            session.messages[3].tool_call_id.as_deref().unwrap(),
            "call_1"
        );
        assert!(
            session.messages[3]
                .content
                .as_ref()
                .unwrap()
                .contains("PermissionPolicy")
        );
    }

    /// Dual-track: persisting the full transcript (not the compacted model
    /// window) keeps older turns available on resume. A synthetic summary
    /// that only exists in the model window must not land in SQLite.
    #[test]
    fn dual_track_persist_full_not_compacted_window() {
        let (mgr, _dir) = make_manager();

        let mut full = Vec::new();
        for i in 0..6 {
            full.push(Message::user(&format!("old user {i}")));
            full.push(Message::assistant(&format!("old assistant {i}")));
        }

        let id = mgr.save(None, &full, "/tmp", "gpt").unwrap();

        // Simulate what a compacted model window looks like (must never be
        // the canonical write after dual-track).
        let compacted_window = vec![
            Message::assistant(
                "[Compressed turns 1-4]\nDecisions made:\n  • keep going\nKey facts:\n  • fact",
            ),
            Message::user("old user 5"),
            Message::assistant("old assistant 5"),
        ];

        // Correct path: rewrite from full (as Run.refresh_context_snapshot now does).
        mgr.save_canonical_transcript(&id, &full).unwrap();
        let resumed = mgr.resume(&id).unwrap().unwrap();
        assert_eq!(resumed.messages.len(), full.len());
        assert_eq!(
            resumed.messages[0].content.as_deref(),
            Some("old user 0"),
            "oldest turns must survive resume"
        );
        assert!(
            !resumed.messages.iter().any(|m| {
                m.content
                    .as_deref()
                    .is_some_and(|c| c.contains("[Compressed turns"))
            }),
            "LLM summary must not appear in the persisted full transcript"
        );

        // Contrast: if we wrongly saved the model window, old turns vanish
        // and the summary leaks into UI resume.
        mgr.save_canonical_transcript(&id, &compacted_window)
            .unwrap();
        let wrong = mgr.resume(&id).unwrap().unwrap();
        assert_eq!(wrong.messages.len(), compacted_window.len());
        assert!(
            wrong.messages[0]
                .content
                .as_deref()
                .is_some_and(|c| c.contains("[Compressed turns")),
            "sanity: compacted window really would poison resume if persisted"
        );

        // Restore full again — resume recovers all turns (the dual-track contract).
        mgr.save_canonical_transcript(&id, &full).unwrap();
        let recovered = mgr.resume(&id).unwrap().unwrap();
        assert_eq!(recovered.messages.len(), full.len());
        assert_eq!(recovered.messages[0].content.as_deref(), Some("old user 0"));
    }

    #[test]
    fn model_window_checkpoint_survives_next_run_and_merges_new_messages() {
        let (mgr, _dir) = make_manager();
        let full = vec![
            Message::user("old user"),
            Message::assistant("old assistant"),
            Message::user("recent user"),
            Message::assistant("recent assistant").with_reasoning(ReasoningState {
                text: Some("reasoning".into()),
                encrypted_content: Some("opaque-checkpoint".into()),
                signature: Some("signature".into()),
                summary: None,
            }),
        ];
        let id = mgr.save(None, &full, "/tmp", "model-a").unwrap();
        let compacted = full[2..].to_vec();

        mgr.save_model_window_checkpoint(&id, "model-a", &full, &compacted)
            .unwrap();
        mgr.save_canonical_transcript(&id, &full).unwrap();
        let persisted_full = mgr.resume(&id).unwrap().unwrap().messages;
        let initial = mgr
            .load_model_window_checkpoint(&id, &persisted_full, "model-a")
            .unwrap()
            .unwrap();
        assert_eq!(initial.len(), compacted.len());
        assert_eq!(
            initial[0].content.as_deref(),
            compacted[0].content.as_deref()
        );
        assert_eq!(
            initial[1]
                .reasoning
                .as_ref()
                .and_then(|reasoning| reasoning.encrypted_content.as_deref()),
            Some("opaque-checkpoint")
        );

        let mut extended = persisted_full;
        extended.push(Message::user("next run"));
        let restored = mgr
            .load_model_window_checkpoint(&id, &extended, "model-a")
            .unwrap()
            .unwrap();
        assert_eq!(restored.len(), compacted.len() + 1);
        assert_eq!(
            restored[0].content.as_deref(),
            compacted[0].content.as_deref()
        );
        assert_eq!(
            restored
                .last()
                .and_then(|message| message.content.as_deref()),
            Some("next run")
        );

        let mut rewritten = extended;
        rewritten[0] = Message::user("rewound branch");
        assert!(
            mgr.load_model_window_checkpoint(&id, &rewritten, "model-a")
                .unwrap()
                .is_none(),
            "a checkpoint from another transcript branch must not be reused"
        );
    }

    #[test]
    fn model_switch_reuses_compacted_text_but_strips_provider_bound_reasoning() {
        let (mgr, _dir) = make_manager();
        let checkpoint_source = vec![
            Message::user("recent user"),
            Message::assistant("recent assistant").with_reasoning(ReasoningState {
                text: Some("private thinking".into()),
                encrypted_content: Some("provider-a-blob".into()),
                signature: Some("provider-a-signature".into()),
                summary: None,
            }),
        ];
        let id = mgr
            .save(None, &checkpoint_source, "/tmp", "model-a")
            .unwrap();
        mgr.save_model_window_checkpoint(&id, "model-a", &checkpoint_source, &checkpoint_source)
            .unwrap();
        let mut full = checkpoint_source;
        full.push(
            Message::assistant("suffix assistant").with_reasoning(ReasoningState {
                text: Some("suffix private thinking".into()),
                encrypted_content: Some("suffix-provider-a-blob".into()),
                signature: Some("suffix-provider-a-signature".into()),
                summary: None,
            }),
        );

        let restored = mgr
            .load_model_window_checkpoint(&id, &full, "model-b")
            .unwrap()
            .unwrap();

        assert_eq!(restored.len(), 3);
        assert_eq!(restored[1].content.as_deref(), Some("recent assistant"));
        assert!(
            restored[1..]
                .iter()
                .all(|message| message.reasoning.is_none()),
            "provider-bound reasoning in both the checkpoint and appended suffix must not cross a model switch"
        );
    }

    #[test]
    fn snapshot_messages_preserve_opaque_reasoning_via_metadata() {
        let messages = vec![
            Message::assistant("working").with_reasoning(ReasoningState {
                text: Some("plain reasoning".into()),
                encrypted_content: Some("opaque-blob".into()),
                signature: Some("provider-signature".into()),
                summary: None,
            }),
        ];

        let snapshot = messages_for_snapshot(&messages);
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(json.contains(REASONING_METADATA_KEY));
        assert!(json.contains("opaque-blob"));

        let decoded: Vec<Message> = serde_json::from_str(&json).unwrap();
        let (metadata, reasoning) = split_reasoning_from_metadata(decoded[0].metadata.clone());
        assert!(metadata.is_none());
        let reasoning = reasoning.expect("reasoning must survive snapshot JSON");
        assert_eq!(reasoning.encrypted_content.as_deref(), Some("opaque-blob"));
        assert_eq!(reasoning.signature.as_deref(), Some("provider-signature"));
    }

    #[test]
    fn interrupted_resume_keeps_complete_tool_pairs_and_drops_only_dangling_calls() {
        let (mgr, _dir) = make_manager();
        let mut msgs = make_messages();
        msgs.push(Message::assistant_with_tools(
            "unfinished",
            vec![crate::types::ToolCall {
                id: "call_dangling".to_string(),
                call_type: "function".to_string(),
                function: crate::types::FunctionCall {
                    name: "shell".to_string(),
                    arguments: "{}".to_string(),
                },
            }],
        ));
        let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();
        let first = mgr.resume(&id).unwrap().unwrap();
        let prompt_id = first.prompts[0].id.clone();
        mgr.finish_prompt(&prompt_id, "interrupted", &serde_json::json!({}))
            .unwrap();

        let resumed = mgr.resume(&id).unwrap().unwrap();
        assert!(
            resumed
                .messages
                .iter()
                .any(|m| m.role == Role::Tool && m.tool_call_id.as_deref() == Some("call_1"))
        );
        assert!(resumed.messages.iter().any(|m| {
            m.tool_calls
                .as_ref()
                .is_some_and(|calls| calls.iter().any(|call| call.id == "call_1"))
        }));
        assert!(!resumed.messages.iter().any(|m| {
            m.tool_calls
                .as_ref()
                .is_some_and(|calls| calls.iter().any(|call| call.id == "call_dangling"))
        }));
        assert!(!resumed.messages.iter().any(|m| {
            m.content
                .as_deref()
                .is_some_and(|content| content.contains("Execution Interrupted"))
        }));
    }

    #[test]
    fn test_resume_nonexistent() {
        let (mgr, _dir) = make_manager();
        let result = mgr.resume("does-not-exist").unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_rename() {
        let (mgr, _dir) = make_manager();
        let msgs = vec![Message::user("hello")];
        let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();

        assert!(mgr.rename(&id, "My Important Session").unwrap());
        let meta = mgr.get_meta(&id).unwrap().unwrap();
        assert_eq!(meta.title, "My Important Session");
    }

    #[test]
    fn test_rename_nonexistent() {
        let (mgr, _dir) = make_manager();
        assert!(!mgr.rename("nope", "whatever").unwrap());
    }

    #[test]
    fn test_summary() {
        let (mgr, _dir) = make_manager();
        let msgs = vec![Message::user("hello")];
        let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();

        mgr.set_summary(&id, "User said hello and started a new project.")
            .unwrap();
        let meta = mgr.get_meta(&id).unwrap().unwrap();
        assert!(meta.summary.contains("hello"));
    }

    #[test]
    fn test_tags() {
        let (mgr, _dir) = make_manager();
        let msgs = vec![Message::user("hello")];
        let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();

        mgr.add_tags(&id, &["rust", "permission"]).unwrap();
        mgr.add_tags(&id, &["rust", "refactor"]).unwrap(); // "rust" should not duplicate

        let meta = mgr.get_meta(&id).unwrap().unwrap();
        assert!(meta.tags.contains(&"rust".to_string()));
        assert!(meta.tags.contains(&"permission".to_string()));
        assert!(meta.tags.contains(&"refactor".to_string()));
        assert_eq!(meta.tags.len(), 3);
    }

    #[test]
    fn test_archive_and_list() {
        let (mgr, _dir) = make_manager();

        let id1 = mgr
            .save(None, &[Message::user("a")], "/tmp", "gpt")
            .unwrap();
        let id2 = mgr
            .save(None, &[Message::user("b")], "/tmp", "gpt")
            .unwrap();

        mgr.archive(&id1).unwrap();

        // Default list skips archived
        let active = mgr.list(false).unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, id2);

        // Include archived
        let all = mgr.list(true).unwrap();
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn test_unarchive() {
        let (mgr, _dir) = make_manager();
        let id = mgr
            .save(None, &[Message::user("a")], "/tmp", "gpt")
            .unwrap();
        mgr.archive(&id).unwrap();
        assert_eq!(mgr.list(false).unwrap().len(), 0);

        mgr.unarchive(&id).unwrap();
        assert_eq!(mgr.list(false).unwrap().len(), 1);
    }

    #[test]
    fn test_delete_removes_messages() {
        let (mgr, _dir) = make_manager();
        let msgs = make_messages();
        let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();

        mgr.delete(&id).unwrap();

        assert!(mgr.get_meta(&id).unwrap().is_none());
        assert!(mgr.resume(&id).unwrap().is_none());
    }

    #[test]
    fn test_search_by_keyword() {
        let (mgr, _dir) = make_manager();

        mgr.save(None, &[Message::user("Rust内存管理问题")], "/tmp", "gpt")
            .unwrap();
        mgr.save(None, &[Message::user("Python脚本优化")], "/tmp", "gpt")
            .unwrap();
        mgr.save(None, &[Message::user("Docker部署Rust服务")], "/tmp", "gpt")
            .unwrap();

        mgr.set_summary(
            &mgr.list(false).unwrap()[0].id,
            "讨论了Rust的所有权和生命周期",
        )
        .unwrap();

        let results = mgr.search("Rust", 10).unwrap();
        assert_eq!(results.len(), 2);
    }

    #[test]
    fn test_purge_archived() {
        let (mgr, _dir) = make_manager();

        let id1 = mgr
            .save(None, &[Message::user("a")], "/tmp", "gpt")
            .unwrap();
        mgr.save(None, &[Message::user("b")], "/tmp", "gpt")
            .unwrap();
        mgr.archive(&id1).unwrap();

        let deleted = mgr.purge_archived().unwrap();
        assert_eq!(deleted, 1);
        assert_eq!(mgr.list(true).unwrap().len(), 1); // only "b" remains
    }

    #[test]
    fn test_count() {
        let (mgr, _dir) = make_manager();

        mgr.save(None, &[Message::user("a")], "/tmp", "gpt")
            .unwrap();
        let id2 = mgr
            .save(None, &[Message::user("b")], "/tmp", "gpt")
            .unwrap();
        mgr.archive(&id2).unwrap();

        let counts = mgr.count().unwrap();
        assert_eq!(counts.total, 2);
        assert_eq!(counts.active, 1);
        assert_eq!(counts.archived, 1);
    }

    #[test]
    fn test_save_empty_messages() {
        let (mgr, _dir) = make_manager();
        let id = mgr.save(None, &[], "/tmp", "gpt").unwrap();
        let meta = mgr.get_meta(&id).unwrap().unwrap();
        assert_eq!(meta.message_count, 0);
        assert_eq!(meta.title, "Untitled");
    }

    #[test]
    fn test_auto_title_truncates_long() {
        let (mgr, _dir) = make_manager();
        let long_msg = "a".repeat(200);
        let msgs = vec![Message::user(&long_msg)];
        let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();

        let meta = mgr.get_meta(&id).unwrap().unwrap();
        assert!(meta.title.len() <= 80);
        assert_eq!(meta.title, "a".repeat(80));
    }

    #[test]
    fn test_auto_title_handles_multiline() {
        let (mgr, _dir) = make_manager();
        let msgs = vec![Message::user("第一行\n第二行\n第三行")];
        let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();

        let meta = mgr.get_meta(&id).unwrap().unwrap();
        assert_eq!(meta.title, "第一行");
    }

    #[test]
    fn test_display_line() {
        let meta = SessionMeta {
            id: "a1b2c3d4e5f6".to_string(),
            title: "Fix permission bug".to_string(),
            summary: "".to_string(),
            start_time: "2026-06-07T12:00:00Z".to_string(),
            end_time: None,
            message_count: 42,
            prompt_count: 3,
            cwd: "/home/project".to_string(),
            model_used: "gpt-4o".to_string(),
            tags: vec![],
            archived: false,
            parent_session_id: None,
            session_type: "main".to_string(),
            process_time_ms: 0,
            thought_time_ms: 0,
            mode: "build".to_string(),
            pinned_goal: None,
            goal_completed: false,
            pinned: false,
            pinned_at: String::new(),
            active_skills: vec![],
            workspace_mode: "direct".to_string(),
            isolation_kind: "none".to_string(),
            worktree_branch: String::new(),
            base_commit: String::new(),
            source_project_path: String::new(),
            created_at: "2026-06-07T12:00:00Z".to_string(),
            updated_at: "2026-06-07T12:30:00Z".to_string(),
        };
        let line = meta.display_line();
        assert!(line.contains("a1b2c3d4"));
        assert!(line.contains("42 msgs"));
        assert!(line.contains("Fix permission bug"));
        assert!(line.contains("/home/project"));
    }

    #[test]
    fn test_display_line_archived() {
        let meta = SessionMeta {
            id: "a1b2c3d4e5f6".to_string(),
            title: "test".to_string(),
            summary: "".to_string(),
            start_time: "2026-06-07T12:00:00Z".to_string(),
            end_time: None,
            message_count: 1,
            prompt_count: 0,
            cwd: "/tmp".to_string(),
            model_used: "gpt".to_string(),
            tags: vec![],
            archived: true,
            parent_session_id: None,
            session_type: "main".to_string(),
            process_time_ms: 0,
            thought_time_ms: 0,
            mode: "build".to_string(),
            pinned_goal: None,
            goal_completed: false,
            pinned: false,
            pinned_at: String::new(),
            active_skills: vec![],
            workspace_mode: "direct".to_string(),
            isolation_kind: "none".to_string(),
            worktree_branch: String::new(),
            base_commit: String::new(),
            source_project_path: String::new(),
            created_at: "".to_string(),
            updated_at: "".to_string(),
        };
        let line = meta.display_line();
        assert!(line.starts_with("[archived]"));
    }

    #[test]
    fn test_display_line_subagent() {
        let meta = SessionMeta {
            id: "s1s2s3s4s5s6".to_string(),
            title: "research sub-task".to_string(),
            summary: "".to_string(),
            start_time: "2026-06-07T12:00:00Z".to_string(),
            end_time: None,
            message_count: 5,
            prompt_count: 0,
            cwd: "/tmp".to_string(),
            model_used: "subagent".to_string(),
            tags: vec![],
            archived: false,
            parent_session_id: Some("parent123".to_string()),
            session_type: "subagent".to_string(),
            process_time_ms: 0,
            thought_time_ms: 0,
            mode: "build".to_string(),
            pinned_goal: None,
            goal_completed: false,
            pinned: false,
            pinned_at: String::new(),
            active_skills: vec![],
            workspace_mode: "direct".to_string(),
            isolation_kind: "none".to_string(),
            worktree_branch: String::new(),
            base_commit: String::new(),
            source_project_path: String::new(),
            created_at: "".to_string(),
            updated_at: "".to_string(),
        };
        let line = meta.display_line();
        assert!(
            line.contains("[sub]"),
            "subagent sessions should show [sub] tag, got: {}",
            line
        );
    }

    #[test]
    fn test_save_subagent_creates_session() {
        let (mgr, _dir) = make_manager();
        let result = crate::subagent::SubagentResult {
            role_name: "test_role".to_string(),
            subagent_id: "sub-1".to_string(),
            output: "Found 3 files matching pattern".to_string(),
            last_text: "Found 3 files matching pattern".to_string(),
            iterations_used: 2,
            success: true,
            token_input: 0,
            token_output: 0,
        };
        let id = mgr.save_subagent("sub-1", &result).unwrap();
        assert!(!id.is_empty());

        let meta = mgr.get_meta(&id).unwrap().unwrap();
        assert_eq!(meta.session_type, "subagent");
        assert_eq!(meta.message_count, 2);
    }

    #[test]
    fn test_cascading_delete() {
        let (mgr, _dir) = make_manager();

        // 1. Create a parent session
        let parent_id = mgr
            .save(None, &[Message::user("parent")], "/tmp", "gpt")
            .unwrap();

        // 2. Create a child session linked to parent
        let child_id = mgr
            .save_full(
                None,
                &[Message::user("child")],
                "/tmp",
                "gpt",
                Some(&parent_id),
                "subagent",
                None,
                None,
                None,
                true,
            )
            .unwrap();

        // Populate dependent database tables
        let db = mgr.storage.conn();

        // Insert parent records to satisfy foreign key constraints
        db.execute(
            "INSERT INTO agents (id, name, created_at, updated_at) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![
                "agent-1",
                "test agent",
                "2026-07-06T12:00:00Z",
                "2026-07-06T12:00:00Z"
            ],
        )
        .unwrap();

        db.execute(
            "INSERT INTO workflows (id, name, created_at, updated_at) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![
                "wf-1",
                "test workflow",
                "2026-07-06T12:00:00Z",
                "2026-07-06T12:00:00Z"
            ],
        )
        .unwrap();

        db.execute(
            "INSERT INTO cronjobs (id, name, cadence_type, cadence_value, prompt, permission_level, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params!["cron-1", "test cron", "daily", "12", "prompt", "standard", "2026-07-06T12:00:00Z"],
        ).unwrap();

        // recall_memory
        db.execute(
            "INSERT INTO recall_memory (id, session_id, role, content, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params!["rec-1", parent_id, "user", "some recall data", "2026-07-06T12:00:00Z"],
        ).unwrap();

        // conversation_summaries
        db.execute(
            "INSERT INTO conversation_summaries (id, session_id, summary, message_range, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params!["sum-1", parent_id, "some summary", "1-2", "2026-07-06T12:00:00Z"],
        ).unwrap();

        // agent_history
        db.execute(
            "INSERT INTO agent_history (id, agent_id, session_id, trigger, input, output, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params!["hist-1", "agent-1", parent_id, "manual", "input", "output", "2026-07-06T12:00:00Z"],
        ).unwrap();

        // workflow_runs
        db.execute(
            "INSERT INTO workflow_runs (id, workflow_id, session_id, started_at, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params!["run-1", "wf-1", parent_id, "now", "2026-07-06T12:00:00Z"],
        ).unwrap();

        // cronjob_runs
        db.execute(
            "INSERT INTO cronjob_runs (id, cronjob_id, session_id, started_at, status) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params!["cron-run-1", "cron-1", parent_id, "now", "success"],
        ).unwrap();

        // 3. Create dummy files on filesystem
        let session_fs = crate::paths::session_dir(&parent_id);
        std::fs::create_dir_all(&session_fs).unwrap();
        let snapshot_file = crate::paths::session_messages_snapshot_path(&parent_id);
        std::fs::write(&snapshot_file, "[]").unwrap();

        let prompt_fs = crate::paths::prompt_dir(&parent_id, "prompt-test");
        std::fs::create_dir_all(&prompt_fs).unwrap();
        let plan_file = prompt_fs.join("plan.md");
        std::fs::write(&plan_file, "plan content").unwrap();

        // Drop db lock before calling mgr methods (parking_lot::Mutex is NOT reentrant)
        drop(db);

        // Verify everything exists before deletion
        assert!(mgr.get_meta(&parent_id).unwrap().is_some());
        assert!(mgr.get_meta(&child_id).unwrap().is_some());

        let db = mgr.storage.conn();
        assert_eq!(
            db.query_row::<i64, _, _>(
                "SELECT COUNT(*) FROM recall_memory WHERE session_id = ?1",
                rusqlite::params![parent_id],
                |r| r.get(0)
            )
            .unwrap(),
            1
        );
        assert_eq!(
            db.query_row::<i64, _, _>(
                "SELECT COUNT(*) FROM conversation_summaries WHERE session_id = ?1",
                rusqlite::params![parent_id],
                |r| r.get(0)
            )
            .unwrap(),
            1
        );
        assert_eq!(
            db.query_row::<i64, _, _>(
                "SELECT COUNT(*) FROM agent_history WHERE session_id = ?1",
                rusqlite::params![parent_id],
                |r| r.get(0)
            )
            .unwrap(),
            1
        );
        assert_eq!(
            db.query_row::<i64, _, _>(
                "SELECT COUNT(*) FROM workflow_runs WHERE session_id = ?1",
                rusqlite::params![parent_id],
                |r| r.get(0)
            )
            .unwrap(),
            1
        );
        assert_eq!(
            db.query_row::<i64, _, _>(
                "SELECT COUNT(*) FROM cronjob_runs WHERE session_id = ?1",
                rusqlite::params![parent_id],
                |r| r.get(0)
            )
            .unwrap(),
            1
        );
        assert!(snapshot_file.exists());
        assert!(session_fs.exists());

        // Drop db lock before calling mgr.delete (parking_lot::Mutex is NOT reentrant)
        drop(db);

        // 4. Perform Delete
        let deleted = mgr.delete(&parent_id).unwrap();
        assert!(deleted);

        // Verify everything is deleted
        assert!(mgr.get_meta(&parent_id).unwrap().is_none());
        assert!(mgr.get_meta(&child_id).unwrap().is_none()); // child deleted recursively!

        let db = mgr.storage.conn();
        assert_eq!(
            db.query_row::<i64, _, _>(
                "SELECT COUNT(*) FROM recall_memory WHERE session_id = ?1",
                rusqlite::params![parent_id],
                |r| r.get(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(
            db.query_row::<i64, _, _>(
                "SELECT COUNT(*) FROM conversation_summaries WHERE session_id = ?1",
                rusqlite::params![parent_id],
                |r| r.get(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(
            db.query_row::<i64, _, _>(
                "SELECT COUNT(*) FROM agent_history WHERE session_id = ?1",
                rusqlite::params![parent_id],
                |r| r.get(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(
            db.query_row::<i64, _, _>(
                "SELECT COUNT(*) FROM workflow_runs WHERE session_id = ?1",
                rusqlite::params![parent_id],
                |r| r.get(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(
            db.query_row::<i64, _, _>(
                "SELECT COUNT(*) FROM cronjob_runs WHERE session_id = ?1",
                rusqlite::params![parent_id],
                |r| r.get(0)
            )
            .unwrap(),
            0
        );
        assert!(!snapshot_file.exists());
        assert!(!session_fs.exists());
    }

    #[test]
    fn pre_allocate_subagent_session_then_finalize() {
        let (mgr, _dir) = make_manager();
        let parent = mgr.save(None, &make_messages(), "/tmp", "gpt").unwrap();
        {
            let db = mgr.storage.conn();
            db.execute(
                "UPDATE sessions SET project_id = ?1 WHERE id = ?2",
                rusqlite::params!["proj-weather", &parent],
            )
            .unwrap();
        }
        let (child_sid, child_pid) = mgr
            .pre_allocate_subagent_session(
                "researcher",
                Some(&parent),
                Some("run-1"),
                Some("call-1"),
            )
            .unwrap();

        // Session + prompt exist before any messages are written.
        let db = mgr.storage.conn();
        let exists: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE id = ?1 AND session_type = 'subagent'",
                rusqlite::params![child_sid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(exists, 1);
        let child_project: String = db
            .query_row(
                "SELECT project_id FROM sessions WHERE id = ?1",
                rusqlite::params![child_sid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(child_project, "proj-weather");
        let child_cwd: String = db
            .query_row(
                "SELECT cwd FROM sessions WHERE id = ?1",
                rusqlite::params![child_sid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(child_cwd, "/tmp");
        let prompt_status: String = db
            .query_row(
                "SELECT status FROM prompts WHERE id = ?1",
                rusqlite::params![child_pid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(prompt_status, "running");
        drop(db);

        let store = crate::todo::SessionPlanStore::with_storage(Some(mgr.storage.clone()));
        store
            .write_plan(
                Some(&child_sid),
                vec!["Research step".into()],
                false,
                Some(&child_pid),
            )
            .unwrap();
        assert_eq!(
            store.active_source_prompt_id(Some(&child_sid)).as_deref(),
            Some(child_pid.as_str())
        );

        mgr.finalize_subagent_session(
            &child_sid,
            &child_pid,
            "researcher",
            &[Message {
                role: Role::Assistant,
                content: Some("done".into()),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                model: None,
                metadata: None,
                reasoning: None,
                images: None,
            }],
        )
        .unwrap();

        let db = mgr.storage.conn();
        let status: String = db
            .query_row(
                "SELECT status FROM prompts WHERE id = ?1",
                rusqlite::params![child_pid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(status, "completed");
        let msg_count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM session_messages WHERE session_id = ?1",
                rusqlite::params![child_sid],
                |r| r.get(0),
            )
            .unwrap();
        assert!(msg_count >= 2);
    }

    #[test]
    fn snapshot_ref_serialization_matches_owned_messages_byte_for_byte() {
        let mut msg_with_extras = Message::assistant("answer");
        msg_with_extras.model = Some("deepseek-chat".into());
        msg_with_extras.reasoning = Some(ReasoningState::from_text("chain of thought"));
        msg_with_extras.metadata = Some(serde_json::json!({ "k": "v" }));
        let msgs = vec![
            Message::user("hello"),
            msg_with_extras,
            Message::tool("call_1".into(), "result".into(), Some("read_file".into())),
        ];
        let owned_bytes = serde_json::to_vec(&messages_for_snapshot(&msgs)).unwrap();
        let mut streamed = Vec::new();
        write_snapshot_messages(&mut streamed, &msgs).unwrap();
        assert_eq!(streamed, owned_bytes);
    }

    #[test]
    fn incremental_session_save_preserves_prefix_and_handles_rewinds_and_edits() {
        let dir = tempfile::tempdir().unwrap();
        let storage =
            crate::memory::storage::Storage::new(dir.path().join("inc.db").to_str().unwrap())
                .unwrap();
        let mgr = SessionManager::new(storage);
        let mut msgs = vec![Message::user("first"), Message::assistant("reply 1")];
        let sid = mgr.save(None, &msgs, "/tmp", "m1").unwrap();

        // Capture rowid of msg_index=0 before appending a second turn.
        let initial_rowid: i64 = mgr
            .storage
            .conn()
            .query_row(
                "SELECT id FROM session_messages WHERE session_id = ?1 AND msg_index = 0",
                rusqlite::params![sid],
                |r| r.get(0),
            )
            .unwrap();

        // Append turn 2: msg_index=0..2 should NOT be deleted/rewritten!
        msgs.push(Message::user("second"));
        msgs.push(Message::assistant("reply 2"));
        mgr.save(Some(&sid), &msgs, "/tmp", "m1").unwrap();

        let after_append_rowid: i64 = mgr
            .storage
            .conn()
            .query_row(
                "SELECT id FROM session_messages WHERE session_id = ?1 AND msg_index = 0",
                rusqlite::params![sid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            after_append_rowid, initial_rowid,
            "unchanged prefix rows must not be deleted & reinserted on append"
        );
        let resumed = mgr.resume(&sid).unwrap().unwrap();
        assert_eq!(resumed.messages.len(), 4);
        assert_eq!(resumed.messages[3].content.as_deref(), Some("reply 2"));

        // Edit in-place + rewind should accurately update only the changed tail.
        msgs.truncate(2);
        msgs[1] = Message::assistant("reply 1 edited");
        mgr.save(Some(&sid), &msgs, "/tmp", "m1").unwrap();
        let resumed2 = mgr.resume(&sid).unwrap().unwrap();
        assert_eq!(resumed2.messages.len(), 2);
        assert_eq!(resumed2.messages[0].content.as_deref(), Some("first"));
        assert_eq!(
            resumed2.messages[1].content.as_deref(),
            Some("reply 1 edited")
        );
    }

    #[test]
    fn active_skills_persist_and_reload_in_session_meta() {
        let dir = tempfile::tempdir().unwrap();
        let storage =
            crate::memory::storage::Storage::new(dir.path().join("skills.db").to_str().unwrap())
                .unwrap();
        let mgr = SessionManager::new(storage);
        let sid = mgr
            .save(None, &[Message::user("hi")], "/tmp", "m1")
            .unwrap();

        assert!(mgr.get_active_skills(&sid).unwrap().is_empty());

        let skills = vec!["rust-patterns".to_string(), "tdd".to_string()];
        assert!(mgr.set_active_skills(&sid, &skills).unwrap());
        assert_eq!(mgr.get_active_skills(&sid).unwrap(), skills);

        let resumed = mgr.resume(&sid).unwrap().unwrap();
        assert_eq!(resumed.meta.active_skills, skills);

        assert!(mgr.set_active_skills(&sid, &[]).unwrap());
        assert!(mgr.get_active_skills(&sid).unwrap().is_empty());
    }

    #[test]
    fn incremental_transcript_hasher_matches_full_prefix_sha256_byte_for_byte() {
        let mut hasher = IncrementalTranscriptHasher::new();
        assert_eq!(
            hasher.finalize_hex(),
            SessionManager::transcript_prefix_sha256(&[]).unwrap()
        );

        let mut asst = Message::assistant_with_tools(
            "checking file",
            vec![crate::types::ToolCall {
                id: "call_1".into(),
                call_type: "function".into(),
                function: crate::types::FunctionCall {
                    name: "read_file".into(),
                    arguments: r#"{"path":"src/lib.rs"}"#.into(),
                },
            }],
        );
        asst.model = Some("deepseek-reasoner".into());
        asst.reasoning = Some(ReasoningState::from_text("thought step"));
        asst.metadata = Some(serde_json::json!({ "tokens": 42 }));

        let mut user = Message::user("look at screenshot");
        user.images = Some(vec![crate::types::ImageAttachment {
            path: "/tmp/a.png".into(),
            mime_type: "image/png".into(),
            sha256: Some("abc123".into()),
            url: None,
        }]);

        let msgs = vec![
            user,
            asst,
            Message::tool("call_1".into(), "fn main() {}".into(), Some("read_file".into())),
            Message::assistant("all good"),
        ];

        for i in 0..msgs.len() {
            hasher.push(&msgs[i]).unwrap();
            assert_eq!(
                hasher.finalize_hex(),
                SessionManager::transcript_prefix_sha256(&msgs[..=i]).unwrap(),
                "digest mismatch at prefix length {}",
                i + 1
            );
        }
    }

    #[test]
    fn arc_prefix_cache_fast_path_and_purge_archived_cascade() {
        let dir = tempfile::tempdir().unwrap();
        let storage =
            crate::memory::storage::Storage::new(dir.path().join("arc_inc.db").to_str().unwrap())
                .unwrap();
        let mgr = SessionManager::new(storage);
        let initial = vec![Message::user("first"), Message::assistant("reply 1")];
        let sid = mgr.save(None, &initial, "/tmp", "m1").unwrap();
        let (prompt_id, _) = mgr.create_prompt(&sid, "m1").unwrap();

        let mut arc_msgs: Vec<Arc<Message>> = initial.into_iter().map(Arc::new).collect();
        arc_msgs.push(Arc::new(Message::user("second")));
        arc_msgs.push(Arc::new(Message::assistant("reply 2")));

        let mut hasher = IncrementalTranscriptHasher::from_arc_messages(&arc_msgs).unwrap();
        let hash1 = hasher.finalize_hex();

        mgr.save_live_model_window_checkpoint_arc(
            &sid,
            Some(&prompt_id),
            "m1",
            &arc_msgs,
            &[Message::user("second"), Message::assistant("reply 2")],
            Some(&hash1),
        )
        .unwrap();

        let row0_id_before: i64 = mgr
            .storage
            .conn()
            .query_row(
                "SELECT id FROM session_messages WHERE session_id = ?1 AND msg_index = 0",
                rusqlite::params![sid],
                |r| r.get(0),
            )
            .unwrap();

        // Append via live Arc<Message> fast-path (Weak::ptr_eq skips re-reading 0..4).
        let msg5 = Arc::new(Message::assistant("reply 2 continuation"));
        hasher.push(&msg5).unwrap();
        arc_msgs.push(msg5);
        let hash2 = hasher.finalize_hex();

        mgr.save_canonical_transcript_and_checkpoint_arc(
            &sid,
            &arc_msgs,
            &prompt_id,
            "m1",
            &[Message::assistant("reply 2 continuation")],
            Some(&hash2),
        )
        .unwrap();

        let row0_id_after: i64 = mgr
            .storage
            .conn()
            .query_row(
                "SELECT id FROM session_messages WHERE session_id = ?1 AND msg_index = 0",
                rusqlite::params![sid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(row0_id_before, row0_id_after);

        let resumed = mgr.resume(&sid).unwrap().unwrap();
        assert_eq!(resumed.messages.len(), 5);
        let restored_window = mgr
            .load_model_window_checkpoint(&sid, &resumed.messages, "m1")
            .unwrap()
            .expect("checkpoint hash from IncrementalTranscriptHasher must validate");
        assert_eq!(restored_window.len(), 1);

        // Archive and purge_archived must cascade-delete session_messages too.
        mgr.archive(&sid).unwrap();
        assert_eq!(mgr.purge_archived().unwrap(), 1);
        let remaining_msgs: i64 = mgr
            .storage
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM session_messages WHERE session_id = ?1",
                rusqlite::params![sid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(remaining_msgs, 0);
    }

    #[test]
    fn session_artifacts_index_disk_discovery_and_path_resolution() {
        let (mgr, dir) = make_manager();
        let workspace = dir.path().join("proj");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("hello.rs"), "fn main() {}\n").unwrap();

        let sid = mgr
            .save(
                None,
                &[Message::user("plan this")],
                workspace.to_str().unwrap(),
                "gpt",
            )
            .unwrap();

        // 1. Write a bare plan.md via session artifacts dir and upsert into DB.
        let plan_path = crate::paths::redirect_if_session_artifact("plan.md", &sid);
        std::fs::write(&plan_path, "# My Plan\n").unwrap();
        let saved = mgr
            .upsert_artifact(
                &sid,
                Some("p1"),
                "plan.md",
                &plan_path,
                "plan.md",
                "write_file",
                10,
            )
            .unwrap();
        assert_eq!(saved.kind, "plan");

        // 2. Drop a shell-created CSV directly into `~/.agverse/sessions/<sid>/artifacts/`.
        let report_path = crate::paths::session_artifacts_dir(&sid).join("summary.csv");
        std::fs::write(&report_path, "a,b\n1,2\n").unwrap();

        let artifacts = mgr.list_artifacts(&sid).unwrap();
        assert_eq!(artifacts.len(), 2);
        assert!(artifacts.iter().any(|a| a.name == "plan.md" && a.kind == "plan"));
        assert!(artifacts.iter().any(|a| a.name == "summary.csv" && a.kind == "document"));

        // 3. Path resolution resolves both bare planning artifacts and session-relative files.
        assert_eq!(
            mgr.resolve_session_file_path(&sid, "plan.md").unwrap(),
            plan_path
        );
        assert_eq!(
            mgr.resolve_session_file_path(&sid, "hello.rs").unwrap(),
            workspace.join("hello.rs")
        );

        // 4. Deleting session cleans up both DB rows and `~/.agverse/sessions/<sid>/`.
        assert!(mgr.delete(&sid).unwrap());
        assert!(!crate::paths::session_dir(&sid).exists());
        let remaining: i64 = mgr
            .storage
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM session_artifacts WHERE session_id = ?1",
                rusqlite::params![sid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 0);
    }

    #[test]
    fn deleting_isolated_session_cleans_up_cow_workspace() {
        let (mgr, dir) = make_manager();
        let project = dir.path().join("non_git_proj");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("doc.md"), "original\n").unwrap();

        let sid = format!("iso-del-{}", uuid::Uuid::new_v4());
        let meta_dir = crate::paths::session_worktree_meta_dir(&sid);
        let ws_dir = crate::paths::session_worktree_dir(&sid);
        let prov = crate::workspace_isolation::provision_isolated_workspace(
            &project, &meta_dir, &ws_dir, "chat", &sid,
        )
        .unwrap();
        assert_eq!(
            prov.isolation_kind,
            crate::workspace_isolation::IsolationKind::CowClone
        );

        mgr.save(
            Some(&sid),
            &[Message::user("edit doc")],
            ws_dir.to_str().unwrap(),
            "gpt",
        )
        .unwrap();
        mgr.set_workspace_isolation(
            &sid,
            crate::workspace_isolation::SessionWorkspaceMode::Isolated,
            prov.isolation_kind,
            None,
            None,
            Some(project.to_str().unwrap()),
        )
        .unwrap();

        std::fs::write(ws_dir.join("doc.md"), "updated\n").unwrap();
        let changes = mgr.get_workspace_changes(&sid).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].relative_path, "doc.md");

        let report = mgr.apply_workspace_changes_back(&sid).unwrap();
        assert_eq!(report.applied_count, 1);
        assert_eq!(
            std::fs::read_to_string(project.join("doc.md")).unwrap(),
            "updated\n"
        );

        assert!(mgr.delete(&sid).unwrap());
        assert!(
            !meta_dir.exists(),
            "deleting isolated session must clean up worktree/CoW directory"
        );
    }
}
