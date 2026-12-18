use crate::types::Message;
use anyhow::Result;
use chrono::Utc;
use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};
use std::sync::Arc;

use super::cache::*;
use super::snapshot::*;

/// Manages session persistence in SQLite.
/// Uses the same Storage backend as the memory system.
pub struct SessionManager {
    pub(super) storage: crate::memory::storage::Storage,
    /// Bounded in-memory index of recently persisted `session_messages` prefixes
    /// (guarded by SQLite `PRAGMA data_version` + row count/max id), turning
    /// incremental append saves from O(N) full-table reads into O(delta) writes.
    pub(super) prefix_cache: Mutex<SessionPrefixCache>,
    /// Bounded LRU cache (up to 4 active sessions) of zero-copy `Arc<Message>`
    /// canonical transcripts + rolling SHA-256 hashers, guarded by SQLite
    /// `(COUNT(*), MAX(msg_index), MAX(id), MIN(id))` and prompt status.
    pub(super) hot_cache: Mutex<HotSessionCache>,
    /// Serializes multi-run chronological appends into a cron job's dedicated chat session.
    pub(super) cron_append_lock: Mutex<()>,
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
    pub fn new(storage: crate::memory::storage::Storage) -> Self {
        Self {
            storage,
            prefix_cache: Mutex::new(SessionPrefixCache::default()),
            hot_cache: Mutex::new(HotSessionCache::default()),
            cron_append_lock: Mutex::new(()),
        }
    }

    fn snapshot_path(session_id: &str) -> std::path::PathBuf {
        crate::paths::session_messages_snapshot_path(session_id)
    }

    pub(super) fn transcript_prefix_sha256_items<M: SessionMsgRef>(
        messages: &[M],
    ) -> Result<String> {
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

    pub(super) fn transcript_prefix_sha256(messages: &[Message]) -> Result<String> {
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

    /// Zero-copy `Arc<Message>` + optional precomputed SHA-256 variant of
    /// [`save_model_window_checkpoint`].
    pub fn save_model_window_checkpoint_arc(
        &self,
        session_id: &str,
        model_id: &str,
        full_transcript: &[Arc<Message>],
        model_window: &[Message],
        precomputed_prefix_sha256: Option<&str>,
    ) -> Result<()> {
        let owned;
        let hash = match precomputed_prefix_sha256 {
            Some(h) if !h.is_empty() => h,
            _ => {
                owned = Self::transcript_prefix_sha256_items(full_transcript)?;
                &owned
            }
        };
        self.save_model_window_checkpoint_with_hash(
            session_id,
            model_id,
            full_transcript.len(),
            hash,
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

    /// Atomically persist ONLY the live canonical transcript (`O(Δ)` rows in
    /// `session_messages`) WITHOUT rewriting `session_model_windows`.
    ///
    /// Used by mid-turn snapshots so uncompacted / post-compaction turns never
    /// cause `O(N^2)` JSON write amplification on `session_model_windows`
    /// (`load_model_window_checkpoint` already replays messages appended after
    /// the last compaction checkpoint).
    pub(crate) fn save_live_transcript_arc(
        &self,
        session_id: &str,
        prompt_id: Option<&str>,
        full_transcript: &[Arc<Message>],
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
            None,
            false,
        )?;
        let snapshot = Self::snapshot_path(session_id);
        if snapshot.exists() {
            std::fs::remove_file(snapshot)?;
        }
        Ok(())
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
        self.load_model_window_checkpoint_items(session_id, full_transcript, active_model_id, None)
    }

    /// Zero-copy `Arc<Message>` variant of [`load_model_window_checkpoint`].
    /// When `source_message_count == full_transcript.len()` and
    /// `precomputed_full_sha256` is supplied, validates the checkpoint in O(1)
    /// without re-serializing or re-hashing the full transcript.
    pub fn load_model_window_checkpoint_arc(
        &self,
        session_id: &str,
        full_transcript: &[Arc<Message>],
        active_model_id: &str,
        precomputed_full_sha256: Option<&str>,
    ) -> Result<Option<Vec<Message>>> {
        self.load_model_window_checkpoint_items(
            session_id,
            full_transcript,
            active_model_id,
            precomputed_full_sha256,
        )
    }

    fn load_model_window_checkpoint_items<M: SessionMsgRef>(
        &self,
        session_id: &str,
        full_transcript: &[M],
        active_model_id: &str,
        precomputed_full_sha256: Option<&str>,
    ) -> Result<Option<Vec<Message>>> {
        let checkpoint: Option<(usize, String, String, String)> = self
            .storage
            .read_conn()
            .prepare_cached(
                "SELECT source_message_count, source_prefix_sha256, model_id, messages_json
                 FROM session_model_windows WHERE session_id = ?1",
            )?
            .query_row(rusqlite::params![session_id], |row| {
                Ok((
                    row.get::<_, i64>(0)? as usize,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                ))
            })
            .optional()?;
        let Some((source_message_count, expected_hash, checkpoint_model_id, messages_json)) =
            checkpoint
        else {
            return Ok(None);
        };
        let hash_matches = if source_message_count > full_transcript.len() {
            false
        } else if source_message_count == full_transcript.len()
            && let Some(pre) = precomputed_full_sha256
            && !pre.is_empty()
        {
            pre == expected_hash
        } else {
            Self::transcript_prefix_sha256_items(&full_transcript[..source_message_count])?
                == expected_hash
        };
        if !hash_matches {
            self.storage.conn().execute(
                "DELETE FROM session_model_windows WHERE session_id = ?1",
                rusqlite::params![session_id],
            )?;
            return Ok(None);
        }

        let persisted_window: Vec<Message> = serde_json::from_str(&messages_json)?;
        let mut model_window = messages_from_snapshot(persisted_window);
        model_window.extend(
            full_transcript[source_message_count..]
                .iter()
                .map(|m| m.as_message().clone()),
        );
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
        let Some(loaded) = self.resume_messages_arc(session_id).ok().flatten() else {
            return Vec::new();
        };
        let full_hash = loaded.prefix_sha256();
        match self.load_model_window_checkpoint_arc(
            session_id,
            &loaded.messages,
            active_model_id,
            Some(&full_hash),
        ) {
            Ok(Some(window)) => window,
            Ok(None) => loaded.messages.iter().map(|m| (**m).clone()).collect(),
            Err(error) => {
                tracing::warn!(
                    %error,
                    session_id,
                    "failed to load model-window for idle usage"
                );
                loaded.messages.iter().map(|m| (**m).clone()).collect()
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
        // Compare persisted SQLite message count instead of `sessions.updated_at`
        // vs filesystem mtime — metadata updates (rename/pin/create_prompt) bump
        // `updated_at` without committing transcript messages.
        let sqlite_msg_count: usize = {
            let db = self.storage.read_conn();
            db.prepare_cached("SELECT COUNT(*) FROM session_messages WHERE session_id = ?1")?
                .query_row(rusqlite::params![session_id], |row| {
                    Ok(row.get::<_, i64>(0)? as usize)
                })
                .unwrap_or(0)
        };
        if sqlite_msg_count >= messages.len() {
            let _ = std::fs::remove_file(&path);
            return Ok(false);
        }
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

    /// Zero-copy `Arc<Message>` terminal transcript persistence WITHOUT
    /// rewriting `session_model_windows` (used when no unpersisted compaction
    /// Persist the terminal canonical transcript without rewriting
    /// `session_model_windows` (used on terminal completion when no compaction
    /// occurred during the Run).
    pub fn save_canonical_transcript_for_prompt_arc(
        &self,
        session_id: &str,
        messages: &[Arc<Message>],
        prompt_id: &str,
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
            None,
            true,
        )?;
        let snapshot = Self::snapshot_path(session_id);
        if snapshot.exists() {
            std::fs::remove_file(snapshot)?;
        }
        Ok(())
    }

    /// Zero-copy `Arc<Message>` variant of [`save_canonical_transcript`].
    pub fn save_canonical_transcript_arc(
        &self,
        session_id: &str,
        messages: &[Arc<Message>],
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
            None,
            None,
            true,
        )?;
        let snapshot = Self::snapshot_path(session_id);
        if snapshot.exists() {
            std::fs::remove_file(snapshot)?;
        }
        Ok(())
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
}
