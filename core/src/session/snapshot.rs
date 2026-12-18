use super::cache::SessionMsgRef;
use crate::types::{ImageAttachment, Message, ReasoningState};
use anyhow::Result;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub(super) const REASONING_METADATA_KEY: &str = "_reasoning";
pub(super) const IMAGES_METADATA_KEY: &str = "_images";

/// Embed structured reasoning into the session `metadata` JSON blob so it
/// survives SQLite round-trips without a schema migration.
pub(super) fn merge_reasoning_into_metadata(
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
pub(super) fn merge_images_into_metadata(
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
pub(super) fn split_reasoning_from_metadata(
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
pub(super) fn split_images_from_metadata(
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

pub(super) fn merge_ephemeral_into_metadata(message: &Message) -> Option<serde_json::Value> {
    let with_reasoning =
        merge_reasoning_into_metadata(message.metadata.as_ref(), message.reasoning.as_ref());
    merge_images_into_metadata(with_reasoning.as_ref(), message.images.as_ref())
}

pub(super) fn split_ephemeral_from_metadata(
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
pub(super) struct SnapshotMessageRef<'a> {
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
    pub(super) fn from_message(msg: &'a Message) -> Self {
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

pub(super) struct Sha256Writer<'a>(pub(super) &'a mut Sha256);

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

pub(super) fn messages_from_snapshot(messages: Vec<Message>) -> Vec<Message> {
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
pub(super) fn sanitize_interrupted_history(messages: &mut Vec<Message>) {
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

// ── Transcript validation (moved from session.rs tail) ──

pub(super) fn validate_transcript(messages: &[Message]) -> Result<()> {
    validate_transcript_items(messages)
}

pub(super) fn validate_transcript_items<M: SessionMsgRef>(messages: &[M]) -> Result<()> {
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
pub(super) trait RoleExt {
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
