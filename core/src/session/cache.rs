use crate::types::Message;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Weak};

use super::snapshot::{IncrementalTranscriptHasher, Sha256Writer, merge_ephemeral_into_metadata};

pub(super) const MAX_CACHED_SESSION_PREFIXES: usize = 32;
pub(super) const MAX_HOT_SESSIONS: usize = 4;

pub(super) struct HotSessionEntry {
    pub(super) msg_count: usize,
    pub(super) max_msg_index: i64,
    pub(super) max_row_id: i64,
    pub(super) min_row_id: i64,
    pub(super) messages: Vec<Arc<Message>>,
    pub(super) hasher: IncrementalTranscriptHasher,
    pub(super) last_used: u64,
}

#[derive(Default)]
pub(super) struct HotSessionCache {
    pub(super) entries: HashMap<String, HotSessionEntry>,
    pub(super) tick: u64,
}

impl HotSessionCache {
    pub(super) fn touch_get(&mut self, session_id: &str) -> Option<&HotSessionEntry> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let entry = self.entries.get_mut(session_id)?;
        entry.last_used = tick;
        Some(entry)
    }

    pub(super) fn put(&mut self, session_id: String, mut entry: HotSessionEntry) {
        if self.entries.len() >= MAX_HOT_SESSIONS
            && !self.entries.contains_key(&session_id)
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        self.tick = self.tick.wrapping_add(1);
        entry.last_used = self.tick;
        self.entries.insert(session_id, entry);
    }

    pub(super) fn invalidate(&mut self, session_id: &str) {
        self.entries.remove(session_id);
    }
}

pub(super) struct CachedSessionRow {
    pub(super) prompt_id: String,
    pub(super) weak_arc: Option<Weak<Message>>,
    pub(super) digest: [u8; 32],
}

impl CachedSessionRow {
    #[inline]
    pub(super) fn same_live_arc(&self, ptr: Option<*const Message>) -> bool {
        match (&self.weak_arc, ptr) {
            (Some(weak), Some(p)) => weak.strong_count() > 0 && std::ptr::eq(weak.as_ptr(), p),
            _ => false,
        }
    }
}

pub(super) struct CachedSessionPrefix {
    pub(super) data_version: i64,
    pub(super) db_max_row_id: i64,
    pub(super) rows: Vec<CachedSessionRow>,
    /// Optional rolling SHA-256 over the cached prefix so O(delta) appends
    /// (e.g. `append_cron_turn`) never reload or re-hash historical messages.
    pub(super) transcript_hasher: Option<IncrementalTranscriptHasher>,
    pub(super) last_used: u64,
}

#[derive(Default)]
pub(super) struct SessionPrefixCache {
    pub(super) entries: HashMap<String, CachedSessionPrefix>,
    pub(super) tick: u64,
}

impl SessionPrefixCache {
    pub(super) fn touch_get(&mut self, session_id: &str) -> Option<&CachedSessionPrefix> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let entry = self.entries.get_mut(session_id)?;
        entry.last_used = tick;
        Some(entry)
    }

    pub(super) fn put(&mut self, session_id: String, mut entry: CachedSessionPrefix) {
        if self.entries.len() >= MAX_CACHED_SESSION_PREFIXES
            && !self.entries.contains_key(&session_id)
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        self.tick = self.tick.wrapping_add(1);
        entry.last_used = self.tick;
        self.entries.insert(session_id, entry);
    }

    pub(super) fn invalidate(&mut self, session_id: &str) {
        self.entries.remove(session_id);
    }
}

pub(super) trait SessionMsgRef {
    fn as_message(&self) -> &Message;
    fn weak_arc(&self) -> Option<Weak<Message>> {
        None
    }
    fn arc_ptr(&self) -> Option<*const Message> {
        None
    }
    fn to_arc(&self) -> Option<Arc<Message>> {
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

    #[inline]
    fn to_arc(&self) -> Option<Arc<Message>> {
        Some(Arc::clone(self))
    }
}

#[inline]
pub(super) fn hash_len_prefixed(hasher: &mut Sha256, s: &str) {
    hasher.update((s.len() as u64).to_le_bytes());
    hasher.update(s.as_bytes());
}

pub(super) fn compute_row_digest_from_cols(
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

pub(super) fn compute_row_digest_from_msg(prompt_id: &str, msg: &Message) -> [u8; 32] {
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
