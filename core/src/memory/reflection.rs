//! Background reflection daemon — creates session-scoped conversation
//! summaries and separately extracts deduplicated durable facts.
//!
//! Only active in Deep mode when `reflection_model` is configured.
//! Progress is persisted in SQLite, so restarts never lose the cursor or
//! require conversation messages to be copied into an in-memory buffer.

use anyhow::{Context, Result};
use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

use crate::client::OpenAIClient;
use crate::memory::MemoryManager;
use crate::memory::agverse_md::{
    self, FactDisposition, FactScope, classify_fact, normalize_section_name, scope_for_section,
};
use crate::memory::storage::Storage;
use crate::types::Message;

static REFLECTION_PERSIST_LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();

pub(crate) fn reflection_persistence_guard() -> parking_lot::MutexGuard<'static, ()> {
    REFLECTION_PERSIST_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
}

pub(crate) struct AgverseFileOperation {
    storage: Storage,
    id: Option<String>,
    path: std::path::PathBuf,
    original: Option<String>,
    changed: bool,
    finished: bool,
}

impl AgverseFileOperation {
    pub(crate) fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    pub(crate) fn finish(&mut self) {
        self.finished = true;
        if let Some(id) = &self.id {
            let _ = self
                .storage
                .conn()
                .execute("DELETE FROM reflection_file_operations WHERE id = ?1", [id]);
        }
    }
}

impl Drop for AgverseFileOperation {
    fn drop(&mut self) {
        if self.finished || !self.changed {
            return;
        }
        let result = match &self.original {
            Some(content) => write_atomic(&self.path, content),
            None => match std::fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e.into()),
            },
        };
        if let Err(e) = result {
            tracing::error!(path = %self.path.display(), "failed to roll back agverse.md edit: {e}");
            return;
        }
        if let Some(id) = &self.id {
            let _ = self
                .storage
                .conn()
                .execute("DELETE FROM reflection_file_operations WHERE id = ?1", [id]);
        }
    }
}

pub(crate) fn remove_facts_from_agverse_at_path(
    storage: Storage,
    path: PathBuf,
    facts: &[String],
) -> Result<AgverseFileOperation> {
    let original = match std::fs::read_to_string(&path) {
        Ok(content) => Some(content),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let content = original.as_deref().unwrap_or("");
    if facts.is_empty() || original.is_none() {
        return Ok(AgverseFileOperation {
            storage,
            id: None,
            path,
            original,
            changed: false,
            finished: false,
        });
    }
    let keys: HashSet<_> = facts.iter().map(|fact| normalize_fact(fact)).collect();
    let filtered = content
        .lines()
        .filter(|line| {
            let candidate = line.trim().trim_start_matches(['-', '*']).trim();
            let candidate = candidate
                .split_once("] ")
                .map(|(_, text)| text)
                .unwrap_or(candidate);
            !keys.contains(&normalize_fact(candidate))
        })
        .collect::<Vec<_>>()
        .join("\n");
    let updated = filtered + "\n";
    let changed = updated != content;
    if changed {
        let id = uuid::Uuid::new_v4().to_string();
        storage.conn().execute(
            "INSERT INTO reflection_file_operations \
             (id, path, original_content, updated_content, state, created_at) \
             VALUES (?1, ?2, ?3, ?4, 'prepared', ?5)",
            rusqlite::params![
                id,
                path.to_string_lossy(),
                original,
                updated,
                chrono::Utc::now().to_rfc3339()
            ],
        )?;
        if let Err(e) = write_atomic(&path, &updated) {
            let _ = storage.conn().execute(
                "DELETE FROM reflection_file_operations WHERE id = ?1",
                [&id],
            );
            return Err(e);
        }
        return Ok(AgverseFileOperation {
            storage,
            id: Some(id),
            path,
            original,
            changed: true,
            finished: false,
        });
    }
    Ok(AgverseFileOperation {
        storage,
        id: None,
        path,
        original,
        changed: false,
        finished: false,
    })
}

#[derive(Debug, Clone)]
struct PendingMessage {
    id: String,
    sequence: i64,
    role: String,
    content: String,
}

#[derive(Debug, Clone)]
struct ReflectionBatch {
    session_id: String,
    messages: Vec<PendingMessage>,
}

impl ReflectionBatch {
    fn last_sequence(&self) -> i64 {
        self.messages.last().map(|m| m.sequence).unwrap_or(0)
    }

    fn message_range(&self) -> String {
        match (self.messages.first(), self.messages.last()) {
            (Some(first), Some(last)) => format!("{}..{}", first.id, last.id),
            _ => String::new(),
        }
    }
}

#[derive(Clone)]
struct ReflectionRepository {
    storage: Storage,
}

impl ReflectionRepository {
    fn new(storage: Storage) -> Self {
        Self { storage }
    }

    fn enable(&self) -> Result<()> {
        let now = chrono::Utc::now().to_rfc3339();
        let mut db = self.storage.conn();
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE reflection_control SET enabled = 1, updated_at = ?1 WHERE singleton = 1",
            [&now],
        )?;
        // Reset previously disabled sessions back to idle so status() doesn't
        // stay permanently stuck at 'disabled' and try_claim() can claim them.
        tx.execute(
            "UPDATE reflection_state SET status = 'idle', updated_at = ?1 WHERE status = 'disabled'",
            [&now],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn load_pending_batch(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Option<ReflectionBatch>> {
        let db = self.storage.conn();
        let cursor: i64 = db
            .query_row(
                "SELECT last_reflected_sequence FROM reflection_state WHERE session_id = ?1",
                [session_id],
                |row| row.get(0),
            )
            .unwrap_or_default();
        let mut stmt = db.prepare(
            "SELECT id, reflection_sequence, role, content FROM recall_memory \
             WHERE session_id = ?1 AND role IN ('user', 'assistant') AND reflection_sequence > ?2 \
             ORDER BY reflection_sequence ASC LIMIT ?3",
        )?;
        let messages = stmt
            .query_map(rusqlite::params![session_id, cursor, limit as i64], |row| {
                Ok(PendingMessage {
                    id: row.get(0)?,
                    sequence: row.get(1)?,
                    role: row.get(2)?,
                    content: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if messages.is_empty() {
            return Ok(None);
        }
        Ok(Some(ReflectionBatch {
            session_id: session_id.to_string(),
            messages,
        }))
    }

    fn complete_batch(
        &self,
        batch: &ReflectionBatch,
        summary: &str,
        claim_token: &str,
    ) -> Result<()> {
        let now = chrono::Utc::now().to_rfc3339();
        let range = batch.message_range();
        let last_reflected_sequence = batch.last_sequence();
        let mut db = self.storage.conn();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let owns_claim: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM reflection_state \
             WHERE session_id = ?1 AND claim_token = ?2 AND status = 'running')",
            rusqlite::params![batch.session_id, claim_token],
            |row| row.get(0),
        )?;
        let deleted: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM deleted_reflection_sessions WHERE session_id = ?1)",
            [&batch.session_id],
            |row| row.get(0),
        )?;
        let existing_messages: i64 = tx.query_row(
            "SELECT COUNT(*) FROM recall_memory WHERE session_id = ?1 \
             AND reflection_sequence >= ?2 AND reflection_sequence <= ?3",
            rusqlite::params![
                batch.session_id,
                batch.messages.first().map(|m| m.sequence).unwrap_or(0),
                batch.last_sequence()
            ],
            |row| row.get(0),
        )?;
        if !owns_claim || deleted || existing_messages != batch.messages.len() as i64 {
            anyhow::bail!("reflection claim was cancelled before persistence");
        }
        tx.execute(
            "INSERT INTO conversation_summaries \
             (id, session_id, summary, message_range, created_at) \
             SELECT ?1, ?2, ?3, ?4, ?5 \
             WHERE NOT EXISTS (SELECT 1 FROM conversation_summaries WHERE session_id = ?2 AND message_range = ?4)",
            rusqlite::params![uuid::Uuid::new_v4().to_string(), batch.session_id, summary, range, now],
        )?;
        tx.execute(
            "INSERT INTO reflection_state \
             (session_id, last_reflected_sequence, status, last_attempt_at, last_success_at, last_error, last_error_at, claim_token, updated_at) \
             VALUES (?1, ?2, 'idle', ?3, ?3, '', '', '', ?3) \
             ON CONFLICT(session_id) DO UPDATE SET \
               last_reflected_sequence = MAX(last_reflected_sequence, excluded.last_reflected_sequence), \
               status = 'idle', last_attempt_at = excluded.last_attempt_at, \
               last_success_at = excluded.last_success_at, claim_token = '', updated_at = excluded.updated_at",
            rusqlite::params![batch.session_id, last_reflected_sequence, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn pending_count(&self, session_id: &str) -> Result<usize> {
        let db = self.storage.conn();
        let count = db.query_row(
            "SELECT COUNT(*) FROM recall_memory r \
             WHERE r.session_id = ?1 AND r.role IN ('user', 'assistant') \
               AND r.reflection_sequence > COALESCE((SELECT last_reflected_sequence FROM reflection_state WHERE session_id = ?1), 0)",
            [session_id],
            |row| row.get::<_, i64>(0),
        )?;
        Ok(count as usize)
    }

    fn pending_sessions(&self) -> Result<Vec<String>> {
        let db = self.storage.conn();
        let mut stmt = db.prepare(
            "SELECT DISTINCT r.session_id FROM recall_memory r \
             LEFT JOIN reflection_state s ON s.session_id = r.session_id \
             WHERE r.role IN ('user', 'assistant') AND r.reflection_sequence > COALESCE(s.last_reflected_sequence, 0) \
             ORDER BY r.session_id",
        )?;
        Ok(stmt
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn try_claim(&self, session_id: &str, lease_seconds: u64) -> Result<Option<String>> {
        let now = chrono::Utc::now();
        let stale_before = (now - chrono::Duration::seconds(lease_seconds as i64)).to_rfc3339();
        let now = now.to_rfc3339();
        let claim_token = uuid::Uuid::new_v4().to_string();
        let db = self.storage.conn();
        let changed = db.execute(
            "INSERT INTO reflection_state \
             (session_id, last_reflected_sequence, status, last_attempt_at, last_success_at, last_error, last_error_at, claim_token, updated_at) \
             SELECT ?1, 0, 'running', ?2, '', '', '', ?3, ?2 \
             WHERE (SELECT enabled FROM reflection_control WHERE singleton = 1) = 1 \
               AND NOT EXISTS (SELECT 1 FROM deleted_reflection_sessions WHERE session_id = ?1) \
             ON CONFLICT(session_id) DO UPDATE SET status = 'running', \
               last_attempt_at = excluded.last_attempt_at, claim_token = excluded.claim_token, updated_at = excluded.updated_at \
             WHERE reflection_state.status != 'disabled' \
               AND (reflection_state.status != 'running' OR reflection_state.last_attempt_at < ?4) \
               AND (SELECT enabled FROM reflection_control WHERE singleton = 1) = 1",
            rusqlite::params![session_id, now, claim_token, stale_before],
        )?;
        Ok((changed == 1).then_some(claim_token))
    }

    fn mark_error(&self, session_id: &str, claim_token: &str, error: &str) -> Result<()> {
        let now = chrono::Utc::now().to_rfc3339();
        self.storage.conn().execute(
            "UPDATE reflection_state SET status = 'error', last_attempt_at = ?1, \
             last_error = ?2, last_error_at = ?1, claim_token = '', updated_at = ?1 \
             WHERE session_id = ?3 AND claim_token = ?4",
            rusqlite::params![now, error, session_id, claim_token],
        )?;
        Ok(())
    }

    fn ensure_pending(&self, session_id: &str) -> Result<()> {
        let now = chrono::Utc::now().to_rfc3339();
        let db = self.storage.conn();
        db.execute(
            "INSERT INTO reflection_state \
             (session_id, last_reflected_sequence, status, last_attempt_at, last_success_at, last_error, last_error_at, claim_token, updated_at) \
             SELECT ?1, 0, 'idle', '', '', '', '', '', ?2 \
             WHERE (SELECT enabled FROM reflection_control WHERE singleton = 1) = 1 \
               AND NOT EXISTS (SELECT 1 FROM deleted_reflection_sessions WHERE session_id = ?1) \
             ON CONFLICT(session_id) DO UPDATE SET \
               status = CASE WHEN status = 'disabled' THEN 'idle' ELSE status END, updated_at = excluded.updated_at \
             WHERE (SELECT enabled FROM reflection_control WHERE singleton = 1) = 1",
            rusqlite::params![session_id, now],
        )?;
        Ok(())
    }

    fn owns_claim(&self, session_id: &str, claim_token: &str) -> Result<bool> {
        Ok(self.storage.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM reflection_state s \
             WHERE s.session_id = ?1 AND s.claim_token = ?2 AND s.status = 'running' \
               AND NOT EXISTS (SELECT 1 FROM deleted_reflection_sessions d WHERE d.session_id = s.session_id))",
            rusqlite::params![session_id, claim_token],
            |row| row.get(0),
        )?)
    }

    /// Resolve the real project workspace root for a session, or `None` for
    /// general/adhoc chats so facts never leak into throwaway session directories.
    fn session_project_root(&self, session_id: &str) -> Result<Option<PathBuf>> {
        let db = self.storage.conn();
        let row: Option<(String, String, String)> = db
            .query_row(
                "SELECT COALESCE(cwd, ''), COALESCE(project_id, ''), COALESCE(source_project_path, '') \
                 FROM sessions WHERE id = ?1",
                [session_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((cwd, project_id, source_project_path)) = row else {
            return Ok(None);
        };
        Ok(resolve_real_project_root(
            &cwd,
            &project_id,
            &source_project_path,
        ))
    }

    fn find_active_fact_by_id(&self, id_or_key: &str) -> Result<Option<DurableFactEntry>> {
        let needle = id_or_key.trim();
        if needle.is_empty() {
            return Ok(None);
        }
        let db = self.storage.conn();
        let row = db
            .query_row(
                "SELECT fact_key, short_id, content, section, scope, status, pinned, source_session, updated_at, created_at \
                 FROM reflection_facts \
                 WHERE status = 'active' AND (short_id = ?1 OR fact_key = ?1) \
                 LIMIT 1",
                [needle],
                row_to_durable_fact,
            )
            .optional()?;
        if row.is_some() {
            return Ok(row);
        }
        // Fallback for legacy rows whose short_id wasn't backfilled yet.
        let mut stmt = db.prepare(
            "SELECT fact_key, short_id, content, section, scope, status, pinned, source_session, updated_at, created_at \
             FROM reflection_facts WHERE status = 'active'",
        )?;
        let rows = stmt
            .query_map([], row_to_durable_fact)?
            .filter_map(|r| r.ok());
        for entry in rows {
            if entry.short_id == needle {
                return Ok(Some(entry));
            }
        }
        Ok(None)
    }

    fn list_active_facts(&self, limit: usize) -> Result<Vec<DurableFactEntry>> {
        let db = self.storage.conn();
        let mut stmt = db.prepare(
            "SELECT fact_key, short_id, content, section, scope, status, pinned, source_session, updated_at, created_at \
             FROM reflection_facts \
             WHERE status = 'active' \
             ORDER BY pinned DESC, updated_at DESC, created_at DESC \
             LIMIT ?1",
        )?;
        let rows = stmt
            .query_map([limit as i64], row_to_durable_fact)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    fn find_conflicting_active_facts(
        &self,
        section: &str,
        new_text: &str,
    ) -> Result<Vec<DurableFactEntry>> {
        let db = self.storage.conn();
        let mut stmt = db.prepare(
            "SELECT fact_key, short_id, content, section, scope, status, pinned, source_session, updated_at, created_at \
             FROM reflection_facts WHERE section = ?1 AND status = 'active'",
        )?;
        let matches = stmt
            .query_map([section], row_to_durable_fact)?
            .filter_map(|r| r.ok())
            .filter(|f| crate::memory::agverse_md::facts_conflict(&f.content, new_text))
            .collect();
        Ok(matches)
    }

    fn record_changelog(
        &self,
        action: &str,
        fact_key: &str,
        short_id: &str,
        section: &str,
        scope: &str,
        old_content: &str,
        new_content: &str,
        reason: &str,
        source_session: &str,
    ) -> Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        let now = chrono::Utc::now().to_rfc3339();
        self.storage.conn().execute(
            "INSERT INTO reflection_changelog \
             (id, action, fact_key, short_id, section, scope, old_content, new_content, reason, source_session, undone, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, ?11)",
            rusqlite::params![
                id,
                action,
                fact_key,
                short_id,
                section,
                scope,
                old_content,
                new_content,
                reason,
                source_session,
                now,
            ],
        )?;
        Ok(id)
    }

    fn mark_fact_status(&self, fact_key: &str, status: &str) -> Result<bool> {
        let now = chrono::Utc::now().to_rfc3339();
        let changed = self.storage.conn().execute(
            "UPDATE reflection_facts SET status = ?1, updated_at = ?2 WHERE fact_key = ?3",
            rusqlite::params![status, now, fact_key],
        )?;
        Ok(changed > 0)
    }

    fn store_fact(
        &self,
        fact: &ExtractedFact,
        session_id: &str,
        agverse_owned: bool,
        scope: &str,
        status: &str,
        metadata: &str,
        embedding: &[u8],
    ) -> Result<bool> {
        let now = chrono::Utc::now().to_rfc3339();
        let archival_id = uuid::Uuid::new_v4().to_string();
        let fact_key = normalize_fact(&fact.text);
        let short_id = short_id_for_key(&fact_key);
        let mut db = self.storage.conn();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        // Supersede older unpinned active facts in the same section that conflict.
        // Pinned facts are protected and handled separately as `conflict_pinned`.
        {
            let mut stmt = tx.prepare(
                "SELECT fact_key, content FROM reflection_facts \
                 WHERE section = ?1 AND status = 'active' AND pinned = 0",
            )?;
            let conflicts: Vec<(String, String)> = stmt
                .query_map([&fact.section], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .filter_map(|r| r.ok())
                .filter(|(_, content)| {
                    crate::memory::agverse_md::facts_conflict(content, &fact.text)
                })
                .collect();
            drop(stmt);
            for (old_key, _) in &conflicts {
                if old_key == &fact_key {
                    continue;
                }
                tx.execute(
                    "UPDATE reflection_facts SET status = 'superseded', updated_at = ?1 \
                     WHERE fact_key = ?2",
                    rusqlite::params![now, old_key],
                )?;
            }
        }

        let inserted = tx.execute(
            "INSERT OR IGNORE INTO reflection_facts \
             (fact_key, short_id, content, section, archival_id, agverse_owned, scope, status, pinned, source_session, updated_at, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, ?10, ?10)",
            rusqlite::params![
                fact_key,
                short_id,
                fact.text,
                fact.section,
                archival_id,
                agverse_owned as i32,
                scope,
                status,
                session_id,
                now,
            ],
        )?;
        if inserted == 0 {
            // Refresh metadata on duplicate key (same normalized text), preserving pinned flag.
            tx.execute(
                "UPDATE reflection_facts SET short_id = CASE WHEN short_id = '' THEN ?1 ELSE short_id END, \
                 content = ?2, section = ?3, agverse_owned = ?4, \
                 scope = ?5, status = ?6, source_session = ?7, updated_at = ?8 \
                 WHERE fact_key = ?9",
                rusqlite::params![
                    short_id,
                    fact.text,
                    fact.section,
                    agverse_owned as i32,
                    scope,
                    status,
                    session_id,
                    now,
                    fact_key,
                ],
            )?;
        } else {
            tx.execute(
                "INSERT INTO archival_memory (id, content, embedding, metadata, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![archival_id, fact.text, embedding, metadata, now],
            )?;
        }
        tx.execute(
            "INSERT OR IGNORE INTO reflection_fact_sources (fact_key, session_id, created_at) \
             VALUES (?1, ?2, ?3)",
            rusqlite::params![fact_key, session_id, now],
        )?;
        tx.commit()?;
        Ok(inserted == 1)
    }

    fn status(&self) -> Result<ReflectionStatus> {
        let db = self.storage.conn();
        let pending_messages = db.query_row(
            "SELECT COUNT(*) FROM recall_memory r \
             LEFT JOIN reflection_state s ON s.session_id = r.session_id \
             WHERE r.role IN ('user', 'assistant') AND r.reflection_sequence > COALESCE(s.last_reflected_sequence, 0)",
            [],
            |row| row.get::<_, i64>(0),
        )? as usize;
        let summaries_created =
            db.query_row("SELECT COUNT(*) FROM conversation_summaries", [], |row| {
                row.get::<_, i64>(0)
            })? as usize;
        let durable_facts_created = db.query_row(
            "SELECT COUNT(*) FROM reflection_facts WHERE status = 'active'",
            [],
            |row| row.get::<_, i64>(0),
        )? as usize;
        let pinned_conflicts = db
            .query_row(
                "SELECT COUNT(*) FROM reflection_changelog WHERE action = 'conflict_pinned' AND undone = 0",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap_or(0) as usize;
        let status = db.query_row(
            "SELECT CASE \
               WHEN COALESCE((SELECT enabled FROM reflection_control WHERE singleton = 1), 0) = 0 THEN 'disabled' \
               WHEN EXISTS(SELECT 1 FROM reflection_state WHERE status = 'running') THEN 'running' \
               WHEN EXISTS(SELECT 1 FROM reflection_state WHERE status = 'error') THEN 'error' \
               ELSE 'idle' END",
            [],
            |row| row.get::<_, String>(0),
        )?;
        let last_success_at = db.query_row(
            "SELECT COALESCE(MAX(last_success_at), '') FROM reflection_state",
            [],
            |row| row.get::<_, String>(0),
        )?;
        let last_error = db
            .query_row(
                "SELECT last_error FROM reflection_state WHERE last_error_at != '' ORDER BY last_error_at DESC LIMIT 1",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap_or_default();
        Ok(ReflectionStatus {
            enabled: false,
            configured_enabled: false,
            effective_model: String::new(),
            config_error: String::new(),
            status,
            pending_messages,
            summaries_created,
            durable_facts_created,
            pinned_conflicts,
            last_success_at,
            last_error,
        })
    }
}

pub(crate) fn short_id_for_key(fact_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(fact_key.as_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..4])
}

fn row_to_durable_fact(row: &rusqlite::Row) -> rusqlite::Result<DurableFactEntry> {
    let fact_key: String = row.get(0)?;
    let raw_short: String = row.get(1)?;
    let short_id = if raw_short.is_empty() {
        short_id_for_key(&fact_key)
    } else {
        raw_short
    };
    Ok(DurableFactEntry {
        fact_key,
        short_id,
        content: row.get(2)?,
        section: row.get(3)?,
        scope: row.get(4)?,
        status: row.get(5)?,
        pinned: row.get::<_, i32>(6)? != 0,
        source_session: row.get(7)?,
        updated_at: row.get(8)?,
        created_at: row.get(9)?,
    })
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ReflectionStatus {
    /// True when the background reflection daemon is actually running.
    pub enabled: bool,
    /// True when reflection is turned on in config (even if model is misconfigured).
    pub configured_enabled: bool,
    /// Effective model key used (or attempted) by reflection.
    pub effective_model: String,
    /// Non-empty when reflection is configured on but cannot start (e.g. missing model).
    pub config_error: String,
    pub status: String,
    pub pending_messages: usize,
    pub summaries_created: usize,
    pub durable_facts_created: usize,
    pub pinned_conflicts: usize,
    pub last_success_at: String,
    pub last_error: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DurableFactEntry {
    pub fact_key: String,
    pub short_id: String,
    pub content: String,
    pub section: String,
    pub scope: String,
    pub status: String,
    pub pinned: bool,
    pub source_session: String,
    pub updated_at: String,
    pub created_at: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MemoryChangeEntry {
    pub id: String,
    /// `"add" | "update" | "delete" | "conflict_pinned"`
    pub action: String,
    pub fact_key: String,
    pub short_id: String,
    pub section: String,
    pub scope: String,
    pub old_content: String,
    pub new_content: String,
    pub reason: String,
    pub source_session: String,
    pub undone: bool,
    pub pinned: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct FlushReport {
    pub batches_processed: usize,
    pub remaining_pending: usize,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ReorganizeReport {
    pub before_chars: usize,
    pub after_chars: usize,
    pub backup_available: bool,
    pub content: String,
}

/// Determine whether a session is tied to a real project repository workspace.
/// Returns `None` for general/adhoc chats (`__adhoc_chat__`, `~/.agverse/sessions/*`,
/// `$HOME`, `/`, or directories without project markers when `project_id` is empty).
pub(crate) fn resolve_real_project_root(
    cwd: &str,
    project_id: &str,
    source_project_path: &str,
) -> Option<PathBuf> {
    let pid = project_id.trim();
    if pid == "__adhoc_chat__" {
        return None;
    }

    let raw_path = if !source_project_path.trim().is_empty() {
        source_project_path.trim()
    } else {
        cwd.trim()
    };
    if raw_path.is_empty() {
        return None;
    }

    let path = PathBuf::from(raw_path);
    let agverse_dir = crate::paths::get_agverse_dir();
    if path == agverse_dir || path.starts_with(agverse_dir.join("sessions")) {
        return None;
    }
    if path == Path::new("/") || path == std::env::temp_dir() {
        return None;
    }
    if let Some(home) = dirs::home_dir()
        && path == home
    {
        return None;
    }

    // Registered non-adhoc project sessions are always real project workspaces.
    if !pid.is_empty() {
        return Some(path);
    }

    // For unregistered/CLI sessions without a project_id, require a project marker
    // so casual chats started in arbitrary folders still route to global memory.
    const MARKERS: &[&str] = &[
        ".git",
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "go.mod",
        "pom.xml",
        "Makefile",
        "agverse.md",
        "AGENTS.md",
    ];
    if MARKERS.iter().any(|m| path.join(m).exists()) {
        Some(path)
    } else {
        None
    }
}

/// Use the LLM to deduplicate, unify language, prune stale snapshots/empty headers,
/// and reorganize `~/.agverse/agverse.md` into the 5 lazy global sections.
/// Always backs up the previous content to `agverse.md.prev.bak` first.
pub async fn reorganize_agverse_md(
    client: &OpenAIClient,
    storage: Storage,
    agverse_path: &Path,
) -> Result<ReorganizeReport> {
    let original = read_md_or_empty(agverse_path)?;
    if original.trim().is_empty() {
        anyhow::bail!("agverse.md is empty — nothing to reorganize.");
    }
    let before_chars = original.chars().count();

    let pinned_facts: Vec<DurableFactEntry> = list_durable_facts(storage, 200)
        .unwrap_or_default()
        .into_iter()
        .filter(|f| f.pinned)
        .collect();
    let pinned_block = if pinned_facts.is_empty() {
        "(none)".to_string()
    } else {
        pinned_facts
            .iter()
            .map(|f| format!("- [PINNED] ({}) {}", f.section, f.content))
            .collect::<Vec<_>>()
            .join("\n")
    };

    let primary_lang = agverse_md::detect_primary_language(&original);
    let system_prompt = format!(
        r#"You are curating `~/.agverse/agverse.md`, an AI agent's always-on Global Core Memory (injected every turn with a 4,000-character budget).

Rewrite the provided `agverse.md` into a clean, deduplicated, high-signal Markdown document.

Allowed H1 sections (STRICT — use ONLY the ones that have real content; OMIT empty sections completely):
1. `# User Profile & Preferences` — user identity, role, background, communication style, AI model/tool/pricing preferences.
2. `# Personal Notes & Context` — general non-project facts: personal interests, domain/finance/life/research context, machine/environment facts, recurring workflows.
3. `# Agent Persona & Rules` — agent name/identity, personality/tone, critical-thinking & behavioral rules, active-project-from-Working-Directory rule.
4. `# Global Coding Conventions` — cross-project programming habits and code style rules.
5. `# Known Projects` — compact catalog of repos the user owns: name, path, and a crisp 1-line description/architecture ONLY (remove stale Phase/progress/test-pass checklists!).

Rules:
- Language consistency: Write ALL prose in {primary_lang}. Do not mix Chinese and English prose inconsistently or leave bilingual duplicate headers.
- Consolidate duplicates across sections (e.g. merge repeated working-directory rules, repeated user background lines, or repeated model preferences into single concise bullets).
- Preserve 100% of real user preferences, persona nuances, coding conventions, personal facts, and project paths. Never invent new facts.
- Preserve EVERY `[PINNED]` fact listed below verbatim in meaning.
- Remove empty sections, redundant meta-manifestos, and stale transient progress logs.
- Keep total length concise (ideally 1,500–3,000 characters, strictly <= 3,500 characters).
- Output ONLY the final Markdown document. No preamble, no explanation, no surrounding code fences."#
    );

    let user_prompt = format!(
        "Pinned facts that MUST be preserved:\n{pinned_block}\n\nCurrent agverse.md to reorganize:\n{original}"
    );
    let messages = vec![Message::system(&system_prompt), Message::user(&user_prompt)];

    let (response, _) = client
        .chat_completion(&messages, &[])
        .await
        .context("AI reorganize LLM call failed")?;

    let cleaned = strip_outer_markdown_fence(&strip_reasoning_tags(&response));
    if cleaned.chars().count() < 20 || !cleaned.contains("# ") {
        anyhow::bail!("AI reorganize returned invalid or empty markdown output");
    }

    let (maintained, _) = agverse_md::maintain_agverse_content(&cleaned);
    let final_content = if maintained.ends_with('\n') {
        maintained
    } else {
        format!("{maintained}\n")
    };

    let _persist_guard = reflection_persistence_guard();
    agverse_md::save_agverse_backup(agverse_path, &original)
        .context("failed to save backup before reorganizing agverse.md")?;
    write_atomic(agverse_path, &final_content).context("failed to write reorganized agverse.md")?;

    Ok(ReorganizeReport {
        before_chars,
        after_chars: final_content.chars().count(),
        backup_available: true,
        content: final_content,
    })
}

fn strip_outer_markdown_fence(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest.split_once('\n').map(|(_, body)| body).unwrap_or(rest);
        let stripped = after_lang.trim_end();
        if let Some(inner) = stripped.strip_suffix("```") {
            return inner.trim().to_string();
        }
        return stripped.trim().to_string();
    }
    trimmed.to_string()
}

pub fn reflection_status(storage: Storage) -> Result<ReflectionStatus> {
    ReflectionRepository::new(storage).status()
}

/// Fast-forward all reflection cursors to the latest stored message sequence,
/// clearing stale pending message backlogs without calling the LLM.
pub fn skip_reflection_backlog(storage: Storage) -> Result<usize> {
    let _persist_guard = reflection_persistence_guard();
    let now = chrono::Utc::now().to_rfc3339();
    let mut db = storage.conn();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let pending_before: i64 = tx.query_row(
        "SELECT COUNT(*) FROM recall_memory r \
         LEFT JOIN reflection_state s ON s.session_id = r.session_id \
         WHERE r.role IN ('user', 'assistant') AND r.reflection_sequence > COALESCE(s.last_reflected_sequence, 0)",
        [],
        |row| row.get(0),
    )?;
    tx.execute(
        "INSERT INTO reflection_state \
         (session_id, last_reflected_sequence, status, last_attempt_at, last_success_at, last_error, last_error_at, claim_token, updated_at) \
         SELECT r.session_id, MAX(r.reflection_sequence), 'idle', '', '', '', '', '', ?1 \
         FROM recall_memory r \
         WHERE r.role IN ('user', 'assistant') \
         GROUP BY r.session_id \
         ON CONFLICT(session_id) DO UPDATE SET \
           last_reflected_sequence = MAX(last_reflected_sequence, excluded.last_reflected_sequence), \
           status = CASE WHEN COALESCE((SELECT enabled FROM reflection_control WHERE singleton = 1), 0) = 0 THEN 'disabled' ELSE 'idle' END, \
           claim_token = '', \
           updated_at = excluded.updated_at",
        [&now],
    )?;
    tx.commit()?;
    Ok(pending_before.max(0) as usize)
}

/// List recent memory changes (add/update/delete/conflict_pinned) newest first.
pub fn list_memory_changes(storage: Storage, limit: usize) -> Result<Vec<MemoryChangeEntry>> {
    let db = storage.conn();
    let mut stmt = db.prepare(
        "SELECT c.id, c.action, c.fact_key, c.short_id, c.section, c.scope, \
                c.old_content, c.new_content, c.reason, c.source_session, c.undone, \
                COALESCE(f.pinned, 0), c.created_at \
         FROM reflection_changelog c \
         LEFT JOIN reflection_facts f ON f.fact_key = c.fact_key \
         ORDER BY c.created_at DESC \
         LIMIT ?1",
    )?;
    let rows = stmt
        .query_map([limit.clamp(1, 200) as i64], |row| {
            let fact_key: String = row.get(2)?;
            let raw_short: String = row.get(3)?;
            let short_id = if raw_short.is_empty() {
                short_id_for_key(&fact_key)
            } else {
                raw_short
            };
            Ok(MemoryChangeEntry {
                id: row.get(0)?,
                action: row.get(1)?,
                fact_key,
                short_id,
                section: row.get(4)?,
                scope: row.get(5)?,
                old_content: row.get(6)?,
                new_content: row.get(7)?,
                reason: row.get(8)?,
                source_session: row.get(9)?,
                undone: row.get::<_, i32>(10)? != 0,
                pinned: row.get::<_, i32>(11)? != 0,
                created_at: row.get(12)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// List active durable facts (pinned first, then newest).
pub fn list_durable_facts(storage: Storage, limit: usize) -> Result<Vec<DurableFactEntry>> {
    ReflectionRepository::new(storage).list_active_facts(limit.clamp(1, 500))
}

/// Pin or unpin a durable fact by `fact_key` or `short_id`.
/// Pinned facts cannot be automatically updated or deleted by background reflection.
pub fn set_fact_pinned(storage: Storage, fact_key_or_short_id: &str, pinned: bool) -> Result<bool> {
    let needle = fact_key_or_short_id.trim();
    if needle.is_empty() {
        return Ok(false);
    }
    let now = chrono::Utc::now().to_rfc3339();
    let db = storage.conn();
    let changed = db.execute(
        "UPDATE reflection_facts SET pinned = ?1, updated_at = ?2 \
         WHERE fact_key = ?3 OR short_id = ?3",
        rusqlite::params![pinned as i32, now, needle],
    )?;
    if changed > 0 {
        return Ok(true);
    }
    // Fallback for legacy rows with empty short_id column
    let target_key: Option<String> = {
        let mut stmt = db.prepare("SELECT fact_key FROM reflection_facts")?;
        stmt.query_map([], |row| row.get::<_, String>(0))?
            .filter_map(|r| r.ok())
            .find(|k| short_id_for_key(k) == needle)
    };
    if let Some(key) = target_key {
        let sid = short_id_for_key(&key);
        let c = db.execute(
            "UPDATE reflection_facts SET pinned = ?1, short_id = ?2, updated_at = ?3 WHERE fact_key = ?4",
            rusqlite::params![pinned as i32, sid, now, key],
        )?;
        return Ok(c > 0);
    }
    Ok(false)
}

fn target_agverse_path_for_scope(storage: &Storage, scope: &str, source_session: &str) -> PathBuf {
    if scope == "project"
        && !source_session.is_empty()
        && let Ok(Some(root)) =
            ReflectionRepository::new(storage.clone()).session_project_root(source_session)
    {
        return root.join("agverse.md");
    }
    crate::paths::get_global_agverse_md_path()
}

/// Undo a previously auto-applied reflection change (`add`, `update`, or `delete`),
/// reverting both SQLite (`reflection_facts`) and the corresponding `agverse.md`.
pub fn undo_memory_change(storage: Storage, change_id: &str) -> Result<bool> {
    let global_path = crate::paths::get_global_agverse_md_path();
    undo_memory_change_at(storage, change_id, Some(&global_path))
}

fn undo_memory_change_at(
    storage: Storage,
    change_id: &str,
    global_path_override: Option<&Path>,
) -> Result<bool> {
    let _persist_guard = reflection_persistence_guard();
    let entry: Option<(String, String, String, String, String, String, String, i32)> = storage
        .conn()
        .query_row(
            "SELECT action, fact_key, section, scope, old_content, new_content, source_session, undone \
             FROM reflection_changelog WHERE id = ?1",
            [change_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            },
        )
        .optional()?;
    let Some((action, fact_key, section, scope, old_content, new_content, source_session, undone)) =
        entry
    else {
        return Ok(false);
    };
    if undone != 0 || action == "conflict_pinned" {
        return Ok(false);
    }

    let md_path = if scope == "project" {
        target_agverse_path_for_scope(&storage, &scope, &source_session)
    } else {
        global_path_override
            .map(Path::to_path_buf)
            .unwrap_or_else(crate::paths::get_global_agverse_md_path)
    };

    let now = chrono::Utc::now().to_rfc3339();
    match action.as_str() {
        "add" => {
            // Revert added fact
            storage.conn().execute(
                "UPDATE reflection_facts SET status = 'reverted', updated_at = ?1 WHERE fact_key = ?2",
                rusqlite::params![now, fact_key],
            )?;
            if !new_content.is_empty() && md_path.exists() {
                let current = read_md_or_empty(&md_path)?;
                let (updated, changed) = agverse_md::remove_bullet_text(&current, &new_content);
                if changed {
                    write_atomic(&md_path, &updated)?;
                }
            }
        }
        "update" => {
            // Revert new fact & restore old fact
            let new_key = normalize_fact(&new_content);
            let old_key = normalize_fact(&old_content);
            let db = storage.conn();
            if !new_key.is_empty() && new_key != old_key {
                db.execute(
                    "UPDATE reflection_facts SET status = 'reverted', updated_at = ?1 WHERE fact_key = ?2",
                    rusqlite::params![now, new_key],
                )?;
            }
            if !old_key.is_empty() {
                db.execute(
                    "UPDATE reflection_facts SET status = 'active', content = ?1, updated_at = ?2 WHERE fact_key = ?3",
                    rusqlite::params![old_content, now, old_key],
                )?;
            }
            drop(db);
            if !old_content.is_empty() && md_path.exists() {
                let current = read_md_or_empty(&md_path)?;
                let (updated, changed) = agverse_md::replace_bullet_text(
                    &current,
                    Some(&section),
                    &new_content,
                    &old_content,
                );
                if changed {
                    write_atomic(&md_path, &updated)?;
                }
            }
        }
        "delete" => {
            // Restore deleted fact
            storage.conn().execute(
                "UPDATE reflection_facts SET status = 'active', updated_at = ?1 WHERE fact_key = ?2",
                rusqlite::params![now, fact_key],
            )?;
            if !old_content.is_empty() {
                let current = read_md_or_empty(&md_path)?;
                let updated = agverse_md::insert_fact_bullet(&current, &section, &old_content);
                write_atomic(&md_path, &updated)?;
            }
        }
        _ => return Ok(false),
    }

    storage.conn().execute(
        "UPDATE reflection_changelog SET undone = 1 WHERE id = ?1",
        [change_id],
    )?;
    Ok(true)
}

/// Resolve a `conflict_pinned` changelog entry:
/// - `apply_new = false`: keep the pinned fact unchanged and dismiss the conflict.
/// - `apply_new = true`: apply the proposed update/delete to the pinned fact & `agverse.md`
///   (preserving `pinned = 1` on updated facts).
pub fn resolve_pinned_conflict(storage: Storage, change_id: &str, apply_new: bool) -> Result<bool> {
    let global_path = crate::paths::get_global_agverse_md_path();
    resolve_pinned_conflict_at(storage, change_id, apply_new, Some(&global_path))
}

fn resolve_pinned_conflict_at(
    storage: Storage,
    change_id: &str,
    apply_new: bool,
    global_path_override: Option<&Path>,
) -> Result<bool> {
    let _persist_guard = reflection_persistence_guard();
    let entry: Option<(String, String, String, String, String, String, String, i32)> = storage
        .conn()
        .query_row(
            "SELECT action, fact_key, section, scope, old_content, new_content, source_session, undone \
             FROM reflection_changelog WHERE id = ?1",
            [change_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            },
        )
        .optional()?;
    let Some((action, old_key, section, scope, old_content, new_content, source_session, undone)) =
        entry
    else {
        return Ok(false);
    };
    if action != "conflict_pinned" || undone != 0 {
        return Ok(false);
    }

    let now = chrono::Utc::now().to_rfc3339();
    if apply_new {
        let md_path = if scope == "project" {
            target_agverse_path_for_scope(&storage, &scope, &source_session)
        } else {
            global_path_override
                .map(Path::to_path_buf)
                .unwrap_or_else(crate::paths::get_global_agverse_md_path)
        };
        if new_content.trim().is_empty() {
            // Apply deletion of pinned fact
            storage.conn().execute(
                "UPDATE reflection_facts SET status = 'deleted', updated_at = ?1 WHERE fact_key = ?2",
                rusqlite::params![now, old_key],
            )?;
            if md_path.exists() {
                let current = read_md_or_empty(&md_path)?;
                let (updated, changed) = agverse_md::remove_bullet_text(&current, &old_content);
                if changed {
                    write_atomic(&md_path, &updated)?;
                }
            }
        } else {
            // Replace pinned fact content while keeping it pinned
            let new_key = normalize_fact(&new_content);
            let new_short = short_id_for_key(&new_key);
            let archival_id = uuid::Uuid::new_v4().to_string();
            let db = storage.conn();
            db.execute(
                "UPDATE reflection_facts SET status = 'superseded', updated_at = ?1 WHERE fact_key = ?2",
                rusqlite::params![now, old_key],
            )?;
            db.execute(
                "INSERT INTO reflection_facts \
                 (fact_key, short_id, content, section, archival_id, agverse_owned, scope, status, pinned, source_session, updated_at, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, 'active', 1, ?7, ?8, ?8) \
                 ON CONFLICT(fact_key) DO UPDATE SET content = excluded.content, section = excluded.section, \
                 status = 'active', pinned = 1, updated_at = excluded.updated_at",
                rusqlite::params![
                    new_key,
                    new_short,
                    new_content,
                    section,
                    archival_id,
                    scope,
                    source_session,
                    now,
                ],
            )?;
            drop(db);
            let current = read_md_or_empty(&md_path)?;
            let (updated, changed) = agverse_md::replace_bullet_text(
                &current,
                Some(&section),
                &old_content,
                &new_content,
            );
            if changed {
                write_atomic(&md_path, &updated)?;
            }
        }
    }

    storage.conn().execute(
        "UPDATE reflection_changelog SET undone = 1 WHERE id = ?1",
        [change_id],
    )?;
    Ok(true)
}

pub fn disable_reflection(storage: Storage) -> Result<()> {
    let _persist_guard = reflection_persistence_guard();
    let now = chrono::Utc::now().to_rfc3339();
    let mut db = storage.conn();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE reflection_control SET enabled = 0, updated_at = ?1 WHERE singleton = 1",
        [&now],
    )?;
    tx.execute(
        "UPDATE reflection_state SET status = 'disabled', claim_token = '', updated_at = ?1",
        [&now],
    )?;
    tx.commit()?;
    Ok(())
}

enum DaemonCommand {
    NotifySession(String),
    FlushNow {
        max_batches: usize,
        reply: oneshot::Sender<FlushReport>,
    },
}

/// Lazy-initialized reflection daemon.
///
/// The Tokio task is NOT spawned in `spawn()` — it is deferred to `start()` or
/// the first `notify_session()` call from within an async runtime.
/// This avoids panicking when `Brain::from_config` is called outside a Tokio
/// runtime (e.g., Tauri's synchronous `setup` closure).
pub struct ReflectionDaemon {
    sender: Mutex<Option<mpsc::Sender<DaemonCommand>>>,
    init: Mutex<Option<DaemonInit>>,
    repository: ReflectionRepository,
}

struct DaemonInit {
    client: OpenAIClient,
    memory: Arc<Mutex<MemoryManager>>,
    trigger_count: usize,
    claim_lease_seconds: u64,
}

impl ReflectionDaemon {
    /// Create the daemon handle without spawning the task yet.
    pub fn spawn(
        client: OpenAIClient,
        memory: Arc<Mutex<MemoryManager>>,
        trigger_count: usize,
        claim_lease_seconds: u64,
    ) -> Self {
        let repository = ReflectionRepository::new(memory.lock().storage());
        let _ = repository.enable();
        if let Ok(sessions) = repository.pending_sessions() {
            for session_id in sessions {
                let _ = repository.ensure_pending(&session_id);
            }
        }
        Self {
            sender: Mutex::new(None),
            init: Mutex::new(Some(DaemonInit {
                client,
                memory,
                trigger_count,
                claim_lease_seconds,
            })),
            repository,
        }
    }

    /// Lazily spawn the background task on first use.
    fn ensure_spawned(&self) {
        let mut sender_guard = self.sender.lock();
        if sender_guard.is_some() {
            return;
        }

        let mut init_guard = self.init.lock();
        let Some(init) = init_guard.take() else {
            return;
        };

        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            // No Tokio runtime — put init back for a later retry.
            *init_guard = Some(init);
            return;
        };

        let (tx, mut receiver) = mpsc::channel::<DaemonCommand>(200);
        let DaemonInit {
            client,
            memory,
            trigger_count,
            claim_lease_seconds,
        } = init;
        let repository = self.repository.clone();

        handle.spawn(async move {
            let initial = repository.pending_sessions().unwrap_or_default();
            let mut queued: HashSet<String> = initial.iter().cloned().collect();
            let mut queue: VecDeque<String> = initial.into();
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
            interval.tick().await;

            loop {
                tokio::select! {
                    maybe_cmd = receiver.recv() => {
                        let Some(cmd) = maybe_cmd else { break; };
                        match cmd {
                            DaemonCommand::NotifySession(session_id) => {
                                if queued.insert(session_id.clone()) {
                                    queue.push_back(session_id.clone());
                                }
                                if repository.pending_count(&session_id).unwrap_or(0) >= trigger_count.max(1)
                                    && reflect_session(&client, &memory, &repository, &session_id, trigger_count.max(1), false, claim_lease_seconds).await
                                    && repository.pending_count(&session_id).unwrap_or(0) == 0
                                {
                                    queued.remove(&session_id);
                                    queue.retain(|queued_id| queued_id != &session_id);
                                }
                            }
                            DaemonCommand::FlushNow { max_batches, reply } => {
                                // Self-heal reflection_control/status in case another process
                                // temporarily flipped SQLite to disabled while this daemon is active.
                                let _ = repository.enable();
                                if let Ok(sessions) = repository.pending_sessions() {
                                    for session_id in sessions {
                                        if queued.insert(session_id.clone()) {
                                            queue.push_back(session_id);
                                        }
                                    }
                                }
                                let mut processed = 0usize;
                                let limit = max_batches.max(1);
                                let mut attempts = 0usize;
                                let max_attempts = queue.len().max(limit);
                                while processed < limit && attempts < max_attempts {
                                    let Some(session_id) = queue.pop_front() else {
                                        break;
                                    };
                                    attempts += 1;
                                    let ok = reflect_session(
                                        &client,
                                        &memory,
                                        &repository,
                                        &session_id,
                                        trigger_count.max(1),
                                        true,
                                        claim_lease_seconds,
                                    )
                                    .await;
                                    if ok {
                                        processed += 1;
                                    }
                                    if repository.pending_count(&session_id).unwrap_or(0) == 0 {
                                        queued.remove(&session_id);
                                    } else {
                                        queue.push_back(session_id);
                                    }
                                }
                                let remaining_pending = repository
                                    .status()
                                    .map(|s| s.pending_messages)
                                    .unwrap_or(0);
                                let _ = reply.send(FlushReport {
                                    batches_processed: processed,
                                    remaining_pending,
                                });
                            }
                        }
                    }
                    _ = interval.tick() => {
                        if let Ok(sessions) = repository.pending_sessions() {
                            for session_id in sessions {
                                if queued.insert(session_id.clone()) {
                                    queue.push_back(session_id);
                                }
                            }
                        }
                        // Catch-up: process up to 3 batches per minute across
                        // queued sessions (round-robin so one failing session
                        // rotates to the back without starving others).
                        for _ in 0..3 {
                            let Some(session_id) = queue.pop_front() else {
                                break;
                            };
                            let _ = reflect_session(&client, &memory, &repository, &session_id, trigger_count.max(1), true, claim_lease_seconds).await;
                            if repository.pending_count(&session_id).unwrap_or(0) == 0 {
                                queued.remove(&session_id);
                            } else {
                                queue.push_back(session_id);
                            }
                        }
                    }
                }
            }

            for session_id in queue {
                let _ = reflect_session(
                    &client,
                    &memory,
                    &repository,
                    &session_id,
                    trigger_count.max(1),
                    true,
                    claim_lease_seconds,
                ).await;
            }
        });

        *sender_guard = Some(tx);
    }

    /// Start the periodic worker before the next message arrives.
    pub fn start(&self) {
        self.ensure_spawned();
    }

    /// Immediately trigger up to `max_batches` reflection batches across
    /// pending sessions (used by the UI "Run Now" button).
    pub async fn flush_now(&self, max_batches: usize) -> Result<FlushReport> {
        self.ensure_spawned();
        let sender = self
            .sender
            .lock()
            .clone()
            .ok_or_else(|| anyhow::anyhow!("reflection daemon is not running"))?;
        let (tx, rx) = oneshot::channel();
        sender
            .send(DaemonCommand::FlushNow {
                max_batches: max_batches.clamp(1, 20),
                reply: tx,
            })
            .await
            .map_err(|_| anyhow::anyhow!("reflection daemon channel closed"))?;
        rx.await
            .map_err(|_| anyhow::anyhow!("reflection flush task exited before replying"))
    }

    /// Notify the worker about a session. Conversation content remains stored
    /// only in recall_memory; the channel carries no duplicate messages.
    pub fn notify_session(&self, session_id: &str) {
        if let Err(e) = self.repository.ensure_pending(session_id) {
            tracing::warn!(session_id, "failed to register reflection work: {e}");
        }
        self.ensure_spawned();
        let guard = self.sender.lock();
        if let Some(sender) = guard.as_ref()
            && let Err(e) = sender.try_send(DaemonCommand::NotifySession(session_id.to_string()))
        {
            tracing::warn!(session_id, "reflection notification dropped: {e}");
        }
    }
}

async fn reflect_session(
    client: &OpenAIClient,
    memory: &Arc<Mutex<MemoryManager>>,
    repository: &ReflectionRepository,
    session_id: &str,
    batch_size: usize,
    force_partial: bool,
    claim_lease_seconds: u64,
) -> bool {
    let batch = match repository.load_pending_batch(session_id, batch_size) {
        Ok(Some(batch)) => batch,
        Ok(None) => return false,
        Err(e) => {
            tracing::warn!(
                session_id,
                "reflection failed to load pending messages: {e}"
            );
            return false;
        }
    };
    if !batch_ready(batch.messages.len(), batch_size, force_partial) {
        return false;
    }

    let claim_token = match repository.try_claim(session_id, claim_lease_seconds) {
        Ok(Some(token)) => token,
        Ok(None) => return false,
        Err(e) => {
            tracing::warn!(session_id, "reflection failed to claim batch: {e}");
            return false;
        }
    };
    match run_reflection(client, memory, repository, &batch, &claim_token).await {
        Ok(facts_created) => {
            tracing::info!(
                session_id,
                messages = batch.messages.len(),
                facts_created,
                "reflection completed"
            );
            true
        }
        Err(e) => {
            let _ = repository.mark_error(session_id, &claim_token, &e.to_string());
            tracing::warn!(session_id, "reflection failed: {e}");
            false
        }
    }
}

fn batch_ready(message_count: usize, batch_size: usize, force_partial: bool) -> bool {
    message_count > 0 && (force_partial || message_count >= batch_size)
}

/// Pre-filter: skip messages that have no durable value.
fn should_skip(role: &str, content: &str) -> bool {
    if content.trim().is_empty() {
        return true;
    }

    // Tool output: pure stdout / exit codes
    if role == "tool"
        && (content.starts_with("stdout:")
            || content.starts_with("exit code")
            || content.starts_with("Output:"))
    {
        return true;
    }

    // Pure error stack traces
    if (content.contains("panic:") || content.contains("Traceback")) && content.lines().count() > 10
    {
        return true;
    }

    false
}

/// A fact extracted by the reflection LLM (legacy shape, mapped to `add`).
#[derive(Debug, Clone, serde::Deserialize)]
struct ExtractedFact {
    section: String,
    text: String,
}

/// Semantic memory patch operation emitted by the reflection LLM.
#[derive(Debug, Clone, serde::Deserialize)]
struct MemoryPatchOp {
    /// `"add" | "update" | "delete" | "noop"`
    #[serde(default)]
    op: String,
    #[serde(default)]
    target_id: Option<String>,
    #[serde(default)]
    section: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct ReflectionOutput {
    summary: String,
    #[serde(default)]
    facts: Vec<ExtractedFact>,
    #[serde(default)]
    operations: Vec<MemoryPatchOp>,
}

/// Produce a session summary, then persist semantic memory patch operations.
async fn run_reflection(
    client: &OpenAIClient,
    memory: &Arc<Mutex<MemoryManager>>,
    repository: &ReflectionRepository,
    batch: &ReflectionBatch,
    claim_token: &str,
) -> Result<usize> {
    let conversation_text = batch
        .messages
        .iter()
        .filter(|m| !should_skip(&m.role, &m.content))
        .map(|m| format!("[{}]: {}", m.role, m.content))
        .collect::<Vec<_>>()
        .join("\n");

    let agverse_path = crate::paths::get_global_agverse_md_path();
    let existing_memory = match tokio::fs::read_to_string(&agverse_path).await {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).context("failed to read agverse.md for reflection"),
    };
    let project_root = repository
        .session_project_root(&batch.session_id)
        .unwrap_or(None);
    let project_label = project_root
        .as_ref()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(str::to_string);
    let active_facts = repository.list_active_facts(80).unwrap_or_default();
    let prompt = build_extraction_prompt_with_facts(
        &conversation_text,
        &existing_memory,
        &active_facts,
        project_label.as_deref(),
    );
    let messages = vec![
        Message::system(&prompt),
        Message::user(
            "Return the result now as exactly one JSON object. Do not include reasoning, prose, or Markdown fences.",
        ),
    ];

    let (response, _) = client
        .chat_completion(&messages, &[])
        .await
        .context("reflection LLM call failed")?;

    let output = match parse_reflection_output(&response) {
        Ok(output) => output,
        Err(first_error) => {
            tracing::warn!(
                session_id = batch.session_id,
                error = %first_error,
                "reflection response was not valid structured JSON; requesting one format repair"
            );
            let repair_messages = vec![
                Message::system(
                    "Repair an AI response into exactly one valid JSON object with this schema: \
                     {\"summary\":\"concise conversation summary\",\"operations\":[{\"op\":\"add\",\"section\":\"User Profile & Preferences\",\"text\":\"durable fact\",\"reason\":\"...\"}]}. \
                     Preserve the meaning. Use an empty operations array when needed. Output JSON only.",
                ),
                Message::user(&format!(
                    "Original reflection task:\n{prompt}\n\nResponse to repair:\n{response}"
                )),
            ];
            let (repaired, _) = client
                .chat_completion(&repair_messages, &[])
                .await
                .context("reflection JSON repair call failed")?;
            parse_reflection_output(&repaired).with_context(|| {
                format!("reflection JSON repair failed after initial error: {first_error}")
            })?
        }
    };
    persist_reflection_output(
        memory,
        repository,
        batch,
        claim_token,
        &agverse_path,
        output,
    )
    .await
}

async fn persist_reflection_output(
    memory: &Arc<Mutex<MemoryManager>>,
    repository: &ReflectionRepository,
    batch: &ReflectionBatch,
    claim_token: &str,
    agverse_path: &std::path::Path,
    output: ReflectionOutput,
) -> Result<usize> {
    if output.summary.trim().is_empty() {
        anyhow::bail!("reflection output has an empty conversation summary");
    }
    if !repository.owns_claim(&batch.session_id, claim_token)? {
        anyhow::bail!("reflection claim was cancelled before persistence");
    }

    // Merge modern `operations` with legacy `facts` (mapped to `add` ops).
    let mut ops: Vec<MemoryPatchOp> = output.operations;
    for fact in output.facts {
        ops.push(MemoryPatchOp {
            op: "add".to_string(),
            target_id: None,
            section: Some(fact.section),
            text: Some(fact.text),
            reason: None,
        });
    }

    // Serialize all derived-product writes with permanent session deletion.
    let _persist_guard = reflection_persistence_guard();
    if !repository.owns_claim(&batch.session_id, claim_token)? {
        anyhow::bail!("reflection claim was cancelled before writing memory");
    }

    let project_root = repository.session_project_root(&batch.session_id)?;
    let project_path = project_root.as_ref().map(|root| root.join("agverse.md"));

    let mut global_md = read_md_or_empty(agverse_path)?;
    let mut project_md = match &project_path {
        Some(p) => read_md_or_empty(p)?,
        None => String::new(),
    };
    let mut global_dirty = false;
    let mut project_dirty = false;

    let embedding_model = memory.lock().archival().embedding_model().cloned();
    let embed_text = |text: &str| -> Result<Vec<u8>> {
        if let Some(model) = &embedding_model {
            Ok(crate::memory::embedding::embedding_to_bytes(
                &model.embed_single(text)?,
            ))
        } else {
            Ok(Vec::new())
        }
    };

    let mut archived = 0usize;
    let mut seen_add_keys = HashSet::new();

    for op in ops {
        let kind = op.op.trim().to_ascii_lowercase();
        let reason = op.reason.as_deref().unwrap_or("").trim().to_string();

        match kind.as_str() {
            "noop" | "" => continue,

            "delete" => {
                let Some(target_id) = op
                    .target_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let Some(target) = repository.find_active_fact_by_id(target_id)? else {
                    continue;
                };
                if target.pinned {
                    let _ = repository.record_changelog(
                        "conflict_pinned",
                        &target.fact_key,
                        &target.short_id,
                        &target.section,
                        &target.scope,
                        &target.content,
                        "",
                        if reason.is_empty() {
                            "Reflection proposed deleting a pinned fact"
                        } else {
                            &reason
                        },
                        &batch.session_id,
                    );
                    continue;
                }
                repository.mark_fact_status(&target.fact_key, "deleted")?;
                if target.scope == "project" && project_path.is_some() {
                    let (updated, changed) =
                        agverse_md::remove_bullet_text(&project_md, &target.content);
                    if changed {
                        project_md = updated;
                        project_dirty = true;
                    }
                } else {
                    let (updated, changed) =
                        agverse_md::remove_bullet_text(&global_md, &target.content);
                    if changed {
                        global_md = updated;
                        global_dirty = true;
                    }
                }
                let _ = repository.record_changelog(
                    "delete",
                    &target.fact_key,
                    &target.short_id,
                    &target.section,
                    &target.scope,
                    &target.content,
                    "",
                    &reason,
                    &batch.session_id,
                );
            }

            "update" => {
                let Some(target_id) = op
                    .target_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let Some(new_text) = op.text.as_deref().map(str::trim).filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let Some(target) = repository.find_active_fact_by_id(target_id)? else {
                    continue;
                };
                let section = op
                    .section
                    .as_deref()
                    .and_then(normalize_section_name)
                    .unwrap_or(&target.section)
                    .to_string();

                if classify_fact(&section, new_text) == FactDisposition::Reject {
                    continue;
                }
                if normalize_fact(&target.content) == normalize_fact(new_text) {
                    continue;
                }

                if target.pinned {
                    let _ = repository.record_changelog(
                        "conflict_pinned",
                        &target.fact_key,
                        &target.short_id,
                        &section,
                        &target.scope,
                        &target.content,
                        new_text,
                        if reason.is_empty() {
                            "Reflection proposed updating a pinned fact"
                        } else {
                            &reason
                        },
                        &batch.session_id,
                    );
                    continue;
                }

                // Mark old fact superseded, store updated fact, replace in markdown, log changelog.
                repository.mark_fact_status(&target.fact_key, "superseded")?;
                let scope_str = match scope_for_section(&section) {
                    FactScope::Global => "global",
                    FactScope::Project => {
                        if project_path.is_some() {
                            "project"
                        } else {
                            "global"
                        }
                    }
                };
                let new_fact = ExtractedFact {
                    section: section.clone(),
                    text: new_text.to_string(),
                };
                let metadata = serde_json::json!({
                    "source": "reflection",
                    "section": &section,
                    "scope": scope_str,
                    "agverse_owned": true,
                    "replaces": &target.short_id,
                })
                .to_string();
                let embedding = embed_text(new_text)?;
                if repository.store_fact(
                    &new_fact,
                    &batch.session_id,
                    true,
                    scope_str,
                    "active",
                    &metadata,
                    &embedding,
                )? {
                    archived += 1;
                }

                if scope_str == "project" && project_path.is_some() {
                    let (updated, changed) = agverse_md::replace_bullet_text(
                        &project_md,
                        Some(&section),
                        &target.content,
                        new_text,
                    );
                    if changed {
                        project_md = updated;
                        project_dirty = true;
                    }
                } else {
                    let (updated, changed) = agverse_md::replace_bullet_text(
                        &global_md,
                        Some(&section),
                        &target.content,
                        new_text,
                    );
                    if changed {
                        global_md = updated;
                        global_dirty = true;
                    }
                }

                let new_key = normalize_fact(new_text);
                let _ = repository.record_changelog(
                    "update",
                    &new_key,
                    &short_id_for_key(&new_key),
                    &section,
                    scope_str,
                    &target.content,
                    new_text,
                    &reason,
                    &batch.session_id,
                );
            }

            "add" => {
                let Some(raw_text) = op.text.as_deref().map(str::trim).filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let raw_section = op.section.as_deref().unwrap_or("");
                let section = normalize_section_name(raw_section)
                    .map(str::to_string)
                    .unwrap_or_else(|| raw_section.to_string());
                let key = normalize_fact(raw_text);
                if key.is_empty() || !seen_add_keys.insert(key.clone()) {
                    continue;
                }

                match classify_fact(&section, raw_text) {
                    FactDisposition::Reject => continue,
                    FactDisposition::ArchivalOnly => {
                        let fact = ExtractedFact {
                            section: section.clone(),
                            text: raw_text.to_string(),
                        };
                        let metadata = serde_json::json!({
                            "source": "reflection",
                            "section": &section,
                            "scope": "archival",
                            "agverse_owned": false,
                        })
                        .to_string();
                        let embedding = embed_text(raw_text)?;
                        if repository.store_fact(
                            &fact,
                            &batch.session_id,
                            false,
                            "archival",
                            "active",
                            &metadata,
                            &embedding,
                        )? {
                            archived += 1;
                        }
                    }
                    FactDisposition::AlwaysOn => {
                        let scope_str = match scope_for_section(&section) {
                            FactScope::Global => "global",
                            FactScope::Project => {
                                if project_path.is_some() {
                                    "project"
                                } else {
                                    "global"
                                }
                            }
                        };

                        // Check conflicts with existing active facts in the same section.
                        let conflicts = repository
                            .find_conflicting_active_facts(&section, raw_text)
                            .unwrap_or_default();
                        if let Some(pinned_hit) =
                            conflicts.iter().find(|c| c.pinned && c.fact_key != key)
                        {
                            let _ = repository.record_changelog(
                                "conflict_pinned",
                                &pinned_hit.fact_key,
                                &pinned_hit.short_id,
                                &section,
                                &pinned_hit.scope,
                                &pinned_hit.content,
                                raw_text,
                                if reason.is_empty() {
                                    "New fact conflicts with a pinned rule"
                                } else {
                                    &reason
                                },
                                &batch.session_id,
                            );
                            continue;
                        }

                        let replaced_old = conflicts
                            .iter()
                            .find(|c| !c.pinned && c.fact_key != key)
                            .cloned();

                        let already_in_md = if scope_str == "project" && project_path.is_some() {
                            contains_fact(&project_md, raw_text)
                        } else {
                            contains_fact(&global_md, raw_text)
                        };
                        let agverse_owned = !already_in_md;

                        let fact = ExtractedFact {
                            section: section.clone(),
                            text: raw_text.to_string(),
                        };
                        let metadata = serde_json::json!({
                            "source": "reflection",
                            "section": &section,
                            "scope": scope_str,
                            "agverse_owned": agverse_owned,
                        })
                        .to_string();
                        let embedding = embed_text(raw_text)?;
                        let inserted = repository.store_fact(
                            &fact,
                            &batch.session_id,
                            agverse_owned,
                            scope_str,
                            "active",
                            &metadata,
                            &embedding,
                        )?;
                        if inserted {
                            archived += 1;
                        }

                        if agverse_owned {
                            let target_md = if scope_str == "project" && project_path.is_some() {
                                project_dirty = true;
                                &mut project_md
                            } else {
                                global_dirty = true;
                                &mut global_md
                            };
                            *target_md = agverse_md::append_facts_to_sections(
                                target_md,
                                &[(section.clone(), raw_text.to_string())],
                            );
                        }

                        if inserted {
                            if let Some(old) = replaced_old {
                                let _ = repository.record_changelog(
                                    "update",
                                    &key,
                                    &short_id_for_key(&key),
                                    &section,
                                    scope_str,
                                    &old.content,
                                    raw_text,
                                    if reason.is_empty() {
                                        "Superseded overlapping fact in same section"
                                    } else {
                                        &reason
                                    },
                                    &batch.session_id,
                                );
                            } else {
                                let _ = repository.record_changelog(
                                    "add",
                                    &key,
                                    &short_id_for_key(&key),
                                    &section,
                                    scope_str,
                                    "",
                                    raw_text,
                                    &reason,
                                    &batch.session_id,
                                );
                            }
                        }
                    }
                }
            }

            _ => continue,
        }
    }

    // Persist global & project markdown atomically with maintenance.
    if global_dirty {
        let (maintained, report) = agverse_md::maintain_agverse_content(&global_md);
        if report.pending_expired > 0 || report.trimmed_bullets > 0 {
            tracing::info!(
                pending_expired = report.pending_expired,
                trimmed = report.trimmed_bullets,
                "agverse.md maintenance applied after reflection"
            );
        }
        write_atomic(agverse_path, &maintained)?;
    } else {
        let _ = agverse_md::maintain_agverse_file(agverse_path);
    }

    if project_dirty && let Some(ref path) = project_path {
        write_atomic(path, &project_md)?;
    }

    repository.complete_batch(batch, output.summary.trim(), claim_token)?;
    Ok(archived)
}

fn read_md_or_empty(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(content) => Ok(content),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e).with_context(|| format!("failed to read {}", path.display())),
    }
}

fn write_atomic(path: &std::path::Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("md.reflection.{}.tmp", uuid::Uuid::new_v4()));
    std::fs::write(&temp, content)?;
    std::fs::rename(&temp, path)?;
    Ok(())
}

/// Strip `<think>...</think>` / `<reasoning>...</reasoning>` wrapper blocks
/// emitted by reasoning models before extracting structured JSON candidates.
fn strip_reasoning_tags(input: &str) -> String {
    let mut out = input.to_string();
    for (open, close) in [("<think>", "</think>"), ("<reasoning>", "</reasoning>")] {
        while let Some(start) = out.find(open) {
            if let Some(rel_end) = out[start + open.len()..].find(close) {
                let end = start + open.len() + rel_end + close.len();
                out.replace_range(start..end, "");
            } else {
                // Unclosed think block — stop stripping to avoid erasing the whole payload.
                break;
            }
        }
    }
    out
}

fn parse_reflection_output(response: &str) -> Result<ReflectionOutput> {
    let cleaned = strip_reasoning_tags(response);
    let trimmed = cleaned.trim();
    let mut last_error = None;
    let output = std::iter::once(trimmed)
        .chain(json_object_candidates(trimmed))
        .find_map(
            |candidate| match serde_json::from_str::<ReflectionOutput>(candidate) {
                Ok(output) => Some(output),
                Err(error) => {
                    last_error = Some(error);
                    None
                }
            },
        )
        .with_context(|| {
            let shape = format!(
                "len={}, fenced={}, reasoning={}, open_braces={}, close_braces={}",
                response.len(),
                response.contains("```"),
                response.contains("<think>") || response.contains("reasoning"),
                response.matches('{').count(),
                response.matches('}').count(),
            );
            match last_error {
                Some(error) => format!("reflection model returned invalid JSON ({shape}): {error}"),
                None => format!("reflection model returned no JSON object ({shape})"),
            }
        })?;
    if output.summary.trim().is_empty() {
        anyhow::bail!("reflection model returned an empty conversation summary");
    }
    Ok(output)
}

fn json_object_candidates(input: &str) -> impl Iterator<Item = &str> {
    input
        .char_indices()
        .filter(|(_, ch)| *ch == '{')
        .filter_map(|(start, _)| balanced_json_object(input, start))
}

fn balanced_json_object(input: &str, start: usize) -> Option<&str> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;

    for (offset, ch) in input[start..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    let end = start + offset + ch.len_utf8();
                    return Some(&input[start..end]);
                }
            }
            _ => {}
        }
    }
    None
}

fn normalize_fact(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn contains_fact(existing_memory: &str, fact: &str) -> bool {
    let needle = normalize_fact(fact);
    !needle.is_empty()
        && existing_memory.lines().any(|line| {
            let candidate = line.trim().trim_start_matches(['-', '*']).trim();
            normalize_fact(candidate) == needle
                || candidate
                    .split_once("] ")
                    .is_some_and(|(_, text)| normalize_fact(text) == needle)
        })
}

/// Append extracted facts to their matching sections in agverse.md.
/// Delegates to `agverse_md` which ensures standard sections and replaces conflicts.
#[cfg(test)]
fn append_facts_to_sections(content: &str, facts: &[ExtractedFact]) -> String {
    let pairs: Vec<(String, String)> = facts
        .iter()
        .map(|f| (f.section.clone(), f.text.clone()))
        .collect();
    agverse_md::append_facts_to_sections(content, &pairs)
}

#[cfg(test)]
fn build_extraction_prompt(conversation: &str, existing_memory: &str) -> String {
    build_extraction_prompt_with_facts(conversation, existing_memory, &[], None)
}

fn build_extraction_prompt_with_facts(
    conversation: &str,
    existing_memory: &str,
    active_facts: &[DurableFactEntry],
    project_label: Option<&str>,
) -> String {
    let tracked_block = if active_facts.is_empty() {
        "(none tracked yet)".to_string()
    } else {
        active_facts
            .iter()
            .map(|f| {
                let pin = if f.pinned { " [PINNED]" } else { "" };
                format!("- [id={}]{} ({}) {}", f.short_id, pin, f.section, f.content)
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let lang_sample = if existing_memory.trim().is_empty() {
        conversation
    } else {
        existing_memory
    };
    let primary_lang = agverse_md::detect_primary_language(lang_sample);

    let context_note = match project_label {
        Some(name) => format!(
            "Session context: Project workspace chat (`{name}`). Put cross-project user/personal/persona/coding facts into Global sections, and repo-specific facts into Project sections."
        ),
        None => "Session context: General / non-project chat (personal, research, finance, life, brainstorming, or cross-project discussion). Capture durable personal context, domain knowledge, workflows, preferences, persona rules, and global coding habits into Global sections (`User Profile & Preferences`, `Personal Notes & Context`, `Agent Persona & Rules`, `Global Coding Conventions`, `Known Projects`). Do NOT use Project-local sections unless clearly describing a named repository.".to_string(),
    };

    format!(
        r#"You maintain two distinct memory products for an AI agent.

Return strict JSON with this shape:
{{"summary":"A concise session-scoped summary of what happened in this batch.","operations":[{{"op":"add","section":"Personal Notes & Context","text":"A durable fact","reason":"short reason"}},{{"op":"update","target_id":"abcd1234","section":"User Profile & Preferences","text":"Updated fact","reason":"User changed preference"}},{{"op":"delete","target_id":"ef567890","reason":"Explicitly deprecated"}}]}}

{context_note}

Rules:
- summary: capture decisions, outcomes, and unresolved work in this conversation batch.
- operations: ONLY durable memory patches that will still be true in 3+ months across future conversations — from BOTH general personal/domain chats AND coding project chats.
  - "add": genuinely new durable fact not already covered.
  - "update": semantically refine or replace an existing tracked fact (cite exact `target_id`) when the user clearly changed preferences, upgraded stack, or merged conditional rules.
  - "delete": remove a tracked fact (cite exact `target_id`) ONLY when explicitly abandoned.
- Language consistency: Write ALL fact `text` in {primary_lang} to match Existing Core Memory. Do not randomly switch between English and Chinese.
- Conflict & safety rules:
  - Distinguish ONE-OFF task instructions ("write this email in English", "just this once") from DURABLE preferences ("always reply in Chinese"). NEVER overwrite a durable preference for a one-off task.
  - When rules differ by context (e.g. different repos or prose vs code), merge them into ONE conditional rule via "update" rather than erasing one side.
  - Prefer leaving [PINNED] facts untouched unless the user explicitly overrides them.
- Do NOT put into operations:
  - file paths with line numbers (e.g. foo.rs:123)
  - audit checklists, defect inventories, or numbered bug dumps
  - transient progress / coverage / compile status ("now has", "passing tests", "as of this batch")
  - session-only TODOs, greetings, questions, or a general recap
- Each fact text must be <= 200 characters and stand alone as one bullet.
- Do not repeat anything already present in Existing Core Memory or Tracked Durable Facts.
- Valid sections:
  - Global (cross-project & general chat): "User Profile & Preferences", "Personal Notes & Context", "Agent Persona & Rules", "Global Coding Conventions", "Known Projects"
  - Project-local (active repo only): "Project Overview", "Tech Stack & Commands", "Architecture & Conventions"
- Empty operations array `[]` is preferred when unsure. The summary is still required.

Tracked Durable Facts (use exact `id` for update/delete):
{tracked_block}

Existing Core Memory:
{existing_memory}

Conversation Batch:
{conversation}"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflection_cursor_survives_repository_recreation_without_copying_messages() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("memory.db");
        let storage = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();
        let recall = crate::memory::recall::RecallMemory::without_embedding(storage.clone());
        recall
            .store(
                "session-1",
                "user",
                "Please keep this durable architecture decision",
                None,
            )
            .unwrap();
        recall
            .store(
                "session-1",
                "assistant",
                "I will remember this architecture decision",
                None,
            )
            .unwrap();

        let repository = ReflectionRepository::new(storage.clone());
        repository.enable().unwrap();
        let batch = repository
            .load_pending_batch("session-1", 20)
            .unwrap()
            .unwrap();
        assert_eq!(batch.messages.len(), 2);
        let claim = repository.try_claim("session-1", 2100).unwrap().unwrap();
        repository
            .complete_batch(
                &batch,
                "The session established an architecture decision.",
                &claim,
            )
            .unwrap();
        let reflected: i64 = storage
            .conn()
            .query_row(
                "SELECT last_reflected_sequence FROM reflection_state WHERE session_id = ?1",
                ["session-1"],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(reflected, batch.last_sequence());

        let reopened = ReflectionRepository::new(storage);
        assert!(
            reopened
                .load_pending_batch("session-1", 20)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn explicit_sequence_cursor_survives_deletion_and_vacuum() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("memory.db");
        let storage = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();
        let recall = crate::memory::recall::RecallMemory::without_embedding(storage.clone());
        recall.store("s1", "user", "first", None).unwrap();
        let repository = ReflectionRepository::new(storage.clone());
        repository.enable().unwrap();
        let first = repository.load_pending_batch("s1", 20).unwrap().unwrap();
        let claim = repository.try_claim("s1", 2100).unwrap().unwrap();
        repository
            .complete_batch(&first, "first summary", &claim)
            .unwrap();

        {
            let db = storage.conn();
            db.execute("DELETE FROM recall_memory WHERE session_id = 's1'", [])
                .unwrap();
            db.execute_batch("VACUUM").unwrap();
        }
        recall.store("s1", "user", "second", None).unwrap();

        let second = repository.load_pending_batch("s1", 20).unwrap().unwrap();
        assert_eq!(second.messages.len(), 1);
        assert_eq!(second.messages[0].content, "second");
        assert!(second.messages[0].sequence > first.messages[0].sequence);
    }

    #[test]
    fn periodic_flush_accepts_a_single_pending_message() {
        assert!(!batch_ready(1, 20, false));
        assert!(batch_ready(1, 20, true));
        assert!(!batch_ready(0, 20, true));
    }

    #[test]
    fn unreflected_messages_are_not_pruned() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("memory.db");
        let storage = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();
        let repository = ReflectionRepository::new(storage.clone());
        repository.enable().unwrap();
        let recall = crate::memory::recall::RecallMemory::without_embedding(storage.clone());
        recall.store("s1", "user", "pending", None).unwrap();
        repository.ensure_pending("s1").unwrap();
        assert_eq!(recall.prune_cold_memories(2.0, 1.0, 10).unwrap(), 0);

        let batch = repository.load_pending_batch("s1", 20).unwrap().unwrap();
        let claim = repository.try_claim("s1", 2100).unwrap().unwrap();
        repository.complete_batch(&batch, "done", &claim).unwrap();
        assert_eq!(recall.prune_cold_memories(2.0, 1.0, 10).unwrap(), 1);
    }

    #[test]
    fn standard_mode_messages_remain_eligible_for_cleanup() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("memory.db");
        let storage = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();
        let repository = ReflectionRepository::new(storage.clone());
        repository.enable().unwrap();
        let recall = crate::memory::recall::RecallMemory::without_embedding(storage.clone());
        recall.store("s1", "user", "standard mode", None).unwrap();
        repository.ensure_pending("s1").unwrap();
        disable_reflection(storage).unwrap();

        assert_eq!(recall.prune_cold_memories(2.0, 1.0, 10).unwrap(), 1);
    }

    #[tokio::test]
    async fn deleted_session_cancels_in_flight_reflection() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("memory.db");
        let storage = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        storage.conn().execute(
            "INSERT INTO sessions (id, title, start_time, created_at, updated_at) VALUES ('s1', 'test', ?1, ?1, ?1)",
            [&now],
        ).unwrap();
        let recall = crate::memory::recall::RecallMemory::without_embedding(storage.clone());
        recall.store("s1", "user", "delete me", None).unwrap();
        let repository = ReflectionRepository::new(storage.clone());
        repository.enable().unwrap();
        let batch = repository.load_pending_batch("s1", 20).unwrap().unwrap();
        let claim = repository.try_claim("s1", 2100).unwrap().unwrap();
        crate::session::SessionManager::new(storage.clone())
            .delete("s1")
            .unwrap();

        let memory = Arc::new(Mutex::new(
            crate::memory::MemoryManager::without_embedding(db_path.to_str().unwrap(), 2000, None)
                .unwrap(),
        ));
        let agverse_path = dir.path().join("agverse.md");
        let result = persist_reflection_output(
            &memory,
            &repository,
            &batch,
            &claim,
            &agverse_path,
            ReflectionOutput {
                summary: "must not survive".into(),
                facts: vec![],
                operations: vec![],
            },
        )
        .await;
        assert!(result.is_err());
        assert!(!agverse_path.exists());
        assert_eq!(repository.status().unwrap().summaries_created, 0);
    }

    #[test]
    fn status_keeps_global_last_success_and_last_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("memory.db");
        let storage = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();
        let recall = crate::memory::recall::RecallMemory::without_embedding(storage.clone());
        recall.store("retry", "user", "done", None).unwrap();
        let repository = ReflectionRepository::new(storage);
        repository.enable().unwrap();
        let batch = repository.load_pending_batch("retry", 20).unwrap().unwrap();
        let failure_claim = repository.try_claim("retry", 2100).unwrap().unwrap();
        repository
            .mark_error("retry", &failure_claim, "model unavailable")
            .unwrap();
        let success_claim = repository.try_claim("retry", 2100).unwrap().unwrap();
        repository
            .complete_batch(&batch, "done", &success_claim)
            .unwrap();

        let status = repository.status().unwrap();
        assert_eq!(status.status, "idle");
        assert!(!status.last_success_at.is_empty());
        assert_eq!(status.last_error, "model unavailable");
    }

    #[test]
    fn only_one_worker_can_claim_a_session_batch() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("memory.db");
        let storage = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();
        let first = ReflectionRepository::new(storage.clone());
        let second = ReflectionRepository::new(storage);
        first.enable().unwrap();
        assert!(first.try_claim("session-1", 2100).unwrap().is_some());
        assert!(second.try_claim("session-1", 2100).unwrap().is_none());
    }

    #[test]
    fn disabled_reflection_rejects_old_daemon_claims() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("memory.db");
        let storage = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();
        let repository = ReflectionRepository::new(storage.clone());
        repository.enable().unwrap();
        repository.ensure_pending("s1").unwrap();
        disable_reflection(storage).unwrap();

        assert!(repository.try_claim("s1", 2100).unwrap().is_none());
    }

    #[tokio::test]
    async fn summary_and_durable_facts_are_separate_and_idempotent() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("memory.db");
        let storage = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();
        let recall = crate::memory::recall::RecallMemory::without_embedding(storage.clone());
        recall
            .store("s1", "user", "Use SQLite as the only local database", None)
            .unwrap();
        recall
            .store(
                "s1",
                "assistant",
                "Confirmed the SQLite architecture decision",
                None,
            )
            .unwrap();
        let repository = ReflectionRepository::new(storage.clone());
        repository.enable().unwrap();
        let batch = repository.load_pending_batch("s1", 20).unwrap().unwrap();
        let memory = Arc::new(Mutex::new(
            crate::memory::MemoryManager::without_embedding(db_path.to_str().unwrap(), 2000, None)
                .unwrap(),
        ));
        let agverse_path = dir.path().join("agverse.md");
        tokio::fs::write(&agverse_path, "# Architecture Decisions\n")
            .await
            .unwrap();
        let output = ReflectionOutput {
            summary: "The team selected SQLite for local persistence.".into(),
            facts: vec![
                ExtractedFact {
                    section: "Architecture Decisions".into(),
                    text: "SQLite is the only local database.".into(),
                },
                ExtractedFact {
                    section: "Architecture Decisions".into(),
                    text: "SQLite is the only local database.".into(),
                },
            ],
            operations: vec![],
        };

        let first_claim = repository.try_claim("s1", 2100).unwrap().unwrap();
        persist_reflection_output(
            &memory,
            &repository,
            &batch,
            &first_claim,
            &agverse_path,
            output.clone(),
        )
        .await
        .unwrap();
        let second_claim = repository.try_claim("s1", 2100).unwrap().unwrap();
        persist_reflection_output(
            &memory,
            &repository,
            &batch,
            &second_claim,
            &agverse_path,
            output,
        )
        .await
        .unwrap();

        let db = storage.conn();
        let summaries: i64 = db
            .query_row("SELECT COUNT(*) FROM conversation_summaries", [], |r| {
                r.get(0)
            })
            .unwrap();
        let facts: i64 = db.query_row("SELECT COUNT(*) FROM archival_memory WHERE metadata LIKE '%\"source\":\"reflection\"%'", [], |r| r.get(0)).unwrap();
        drop(db);
        let core = tokio::fs::read_to_string(&agverse_path).await.unwrap();
        assert_eq!(summaries, 1);
        assert_eq!(facts, 1);
        assert_eq!(
            core.matches("SQLite is the only local database.").count(),
            1
        );
        assert!(!core.contains("The team selected SQLite for local persistence."));
    }

    #[test]
    fn fact_provenance_protects_manual_and_shared_core_memory() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("memory.db");
        let storage = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();
        let repository = ReflectionRepository::new(storage.clone());
        let fact = ExtractedFact {
            section: "Architecture Decisions".into(),
            text: "Shared durable fact".into(),
        };
        assert!(
            repository
                .store_fact(&fact, "s1", false, "global", "active", "{}", &[])
                .unwrap()
        );
        assert!(
            !repository
                .store_fact(&fact, "s2", false, "global", "active", "{}", &[])
                .unwrap()
        );

        let db = storage.conn();
        let owned: i64 = db
            .query_row(
                "SELECT agverse_owned FROM reflection_facts WHERE fact_key = ?1",
                [normalize_fact(&fact.text)],
                |row| row.get(0),
            )
            .unwrap();
        let sources: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM reflection_fact_sources WHERE fact_key = ?1",
                [normalize_fact(&fact.text)],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(owned, 0);
        assert_eq!(sources, 2);
    }

    #[test]
    fn file_operation_journal_recovers_prepared_and_committed_edits() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("memory.db");
        let target = dir.path().join("agverse.md");
        let storage = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();

        std::fs::write(&target, "updated").unwrap();
        storage
            .conn()
            .execute(
                "INSERT INTO reflection_file_operations \
             (id, path, original_content, updated_content, state, created_at) \
             VALUES ('prepared', ?1, 'original', 'updated', 'prepared', ?2)",
                rusqlite::params![target.to_string_lossy(), chrono::Utc::now().to_rfc3339()],
            )
            .unwrap();
        drop(storage);
        let storage = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "original");

        std::fs::write(&target, "stale").unwrap();
        storage
            .conn()
            .execute(
                "INSERT INTO reflection_file_operations \
             (id, path, original_content, updated_content, state, created_at) \
             VALUES ('committed', ?1, 'original', 'final', 'committed', ?2)",
                rusqlite::params![target.to_string_lossy(), chrono::Utc::now().to_rfc3339()],
            )
            .unwrap();
        drop(storage);
        let _recovered = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "final");
    }

    #[test]
    fn test_should_skip_short() {
        assert!(!should_skip("user", "ok"));
        assert!(!should_skip("user", "hi there"));
        assert!(!should_skip(
            "user",
            "I prefer using Rust for all backend work"
        ));
    }

    #[test]
    fn test_should_skip_tool_output() {
        assert!(should_skip("tool", "stdout: hello world output here"));
        assert!(should_skip("tool", "exit code: 0"));
        assert!(!should_skip(
            "tool",
            "The build succeeded with warnings about unused imports in main.rs"
        ));
    }

    #[test]
    fn test_should_skip_error_stack() {
        let stack = "panic: thread crashed\n".repeat(15);
        assert!(should_skip("assistant", &stack));
        assert!(!should_skip(
            "assistant",
            "There was a panic: but this is a short message"
        ));
    }

    #[test]
    fn reflection_output_requires_summary_and_structured_facts() {
        let output = parse_reflection_output(
            r#"```json
{"summary":"The team selected Rust.","facts":[{"section":"Tech Stack & Commands","text":"Rust is the backend language."}]}
```"#,
        ).unwrap();
        assert_eq!(output.summary, "The team selected Rust.");
        assert_eq!(output.facts.len(), 1);
        assert!(parse_reflection_output(r#"{"facts":[]}"#).is_err());
    }

    #[test]
    fn reflection_output_accepts_json_wrapped_in_model_reasoning_and_prose() {
        let response = r#"<think>I need to separate the summary from durable facts.</think>
Here is the requested result:
```json
{"summary":"The user fixed reflection persistence.","facts":[]}
```
This follows the requested schema."#;

        let output = parse_reflection_output(response)
            .expect("a valid JSON object embedded in model prose should be parsed");
        assert_eq!(output.summary, "The user fixed reflection persistence.");
        assert!(output.facts.is_empty());
    }

    #[test]
    fn test_build_extraction_prompt_contains_rules() {
        let prompt = build_extraction_prompt("test conversation", "existing fact");
        assert!(prompt.contains("two distinct memory products"));
        assert!(prompt.contains("Existing Core Memory"));
        assert!(prompt.contains("existing fact"));
        assert!(prompt.contains("test conversation"));
        assert!(prompt.contains("<= 200 characters"));
        assert!(prompt.contains("line numbers"));
    }

    #[test]
    fn test_append_facts_to_existing_section() {
        let content = "# Project Overview\n\nSome overview.\n\n# Architecture Decisions\n\n";
        let facts = vec![ExtractedFact {
            section: "Architecture Decisions".to_string(),
            text: "Use SQLite for local storage".to_string(),
        }];
        let result = append_facts_to_sections(content, &facts);
        assert!(result.contains("- Use SQLite for local storage"));
        assert!(result.contains("# Architecture & Conventions"));
    }

    #[test]
    fn test_append_facts_creates_missing_section_not_pending() {
        let content = "# Project Overview\n\nSome overview.\n";
        let facts = vec![ExtractedFact {
            section: "User Preferences".to_string(),
            text: "User prefers dark mode".to_string(),
        }];
        let result = append_facts_to_sections(content, &facts);
        assert!(result.contains("# User Profile & Preferences"));
        assert!(result.contains("- User prefers dark mode"));
        assert!(!result.contains("# Pending Notes"));
        assert!(!result.contains("# Tech Stack & Commands"));
    }

    #[test]
    fn adhoc_and_general_chats_route_to_global_not_throwaway_session_dir() {
        let session_dir = crate::paths::session_dir("test-session-123");
        // Adhoc chat with throwaway session dir MUST NOT be treated as a real project root.
        assert_eq!(
            resolve_real_project_root(&session_dir.to_string_lossy(), "__adhoc_chat__", ""),
            None
        );
        // Isolated worktree chat with a real source_project_path resolves to source_project_path.
        let project_dir = tempfile::TempDir::new().unwrap();
        let worktree_dir = session_dir.join("worktree");
        assert_eq!(
            resolve_real_project_root(
                &worktree_dir.to_string_lossy(),
                "proj-1",
                &project_dir.path().to_string_lossy(),
            ),
            Some(project_dir.path().to_path_buf())
        );
        // Direct project chat with registered project_id resolves to cwd.
        assert_eq!(
            resolve_real_project_root(&project_dir.path().to_string_lossy(), "proj-1", ""),
            Some(project_dir.path().to_path_buf())
        );
        // Unregistered chat in $HOME routes to global memory.
        if let Some(home) = dirs::home_dir() {
            assert_eq!(
                resolve_real_project_root(&home.to_string_lossy(), "", ""),
                None
            );
        }
    }

    #[test]
    fn strip_outer_markdown_fence_unwraps_fenced_response() {
        let fenced = "```markdown\n# User Profile & Preferences\n- Likes Rust\n```";
        assert_eq!(
            strip_outer_markdown_fence(fenced),
            "# User Profile & Preferences\n- Likes Rust"
        );
        let plain = "# User Profile & Preferences\n- Likes Rust";
        assert_eq!(strip_outer_markdown_fence(plain), plain);
    }

    #[tokio::test]
    async fn adhoc_general_chat_writes_personal_and_coding_facts_to_global_not_session_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("memory.db");
        let storage = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();
        let fake_session_dir = dir.path().join("adhoc_session");
        std::fs::create_dir_all(&fake_session_dir).unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        storage
            .conn()
            .execute(
                "INSERT INTO sessions (id, title, cwd, project_id, start_time, created_at, updated_at) \
                 VALUES ('adhoc-1', 'General chat', ?1, '__adhoc_chat__', ?2, ?2, ?2)",
                rusqlite::params![fake_session_dir.to_string_lossy(), now],
            )
            .unwrap();

        let recall = crate::memory::recall::RecallMemory::without_embedding(storage.clone());
        recall
            .store(
                "adhoc-1",
                "user",
                "I focus on Model Risk quantitative finance and always prefer Rust move closures",
                None,
            )
            .unwrap();
        let repository = ReflectionRepository::new(storage.clone());
        repository.enable().unwrap();
        let batch = repository
            .load_pending_batch("adhoc-1", 20)
            .unwrap()
            .unwrap();
        let claim = repository.try_claim("adhoc-1", 2100).unwrap().unwrap();
        let memory = Arc::new(Mutex::new(
            crate::memory::MemoryManager::without_embedding(db_path.to_str().unwrap(), 2000, None)
                .unwrap(),
        ));
        let global_path = dir.path().join("global_agverse.md");

        persist_reflection_output(
            &memory,
            &repository,
            &batch,
            &claim,
            &global_path,
            ReflectionOutput {
                summary: "General chat about quant focus and Rust habit.".into(),
                facts: vec![],
                operations: vec![
                    MemoryPatchOp {
                        op: "add".into(),
                        target_id: None,
                        section: Some("Personal Notes & Context".into()),
                        text: Some("Focuses on quantitative finance Model Risk research.".into()),
                        reason: Some("durable domain context".into()),
                    },
                    MemoryPatchOp {
                        op: "add".into(),
                        target_id: None,
                        section: Some("Global Coding Conventions".into()),
                        text: Some(
                            "Always mark capturing Rust closures with explicit move.".into(),
                        ),
                        reason: Some("cross-project convention".into()),
                    },
                ],
            },
        )
        .await
        .unwrap();

        // Must NOT create a throwaway agverse.md inside the adhoc session directory!
        assert!(!fake_session_dir.join("agverse.md").exists());

        let global_md = std::fs::read_to_string(&global_path).unwrap();
        assert!(global_md.contains("# Personal Notes & Context"));
        assert!(global_md.contains("Focuses on quantitative finance Model Risk research."));
        assert!(global_md.contains("# Global Coding Conventions"));
        assert!(global_md.contains("Always mark capturing Rust closures with explicit move."));
        // Lazy: unpopulated sections must NOT appear!
        assert!(!global_md.contains("# Project Overview"));
        assert!(!global_md.contains("# Tech Stack & Commands"));
    }

    #[test]
    fn strip_reasoning_tags_ignores_example_json_inside_think() {
        let raw = r#"<think>Wait, should I output {"summary": "wrong", "operations": []} or something else?</think>
{"summary": "Real summary", "operations": [{"op": "add", "section": "User Preferences", "text": "Use pnpm"}]}"#;
        let parsed = parse_reflection_output(raw).unwrap();
        assert_eq!(parsed.summary, "Real summary");
        assert_eq!(parsed.operations.len(), 1);
        assert_eq!(parsed.operations[0].op, "add");
    }

    #[tokio::test]
    async fn semantic_patch_update_delete_undo_and_pinned_conflict_lifecycle() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("memory.db");
        let storage = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();
        let recall = crate::memory::recall::RecallMemory::without_embedding(storage.clone());
        recall
            .store("s1", "user", "Use npm for JS projects", None)
            .unwrap();
        recall
            .store("s1", "user", "Always reply in Chinese", None)
            .unwrap();
        let repository = ReflectionRepository::new(storage.clone());
        repository.enable().unwrap();
        let memory = Arc::new(Mutex::new(
            crate::memory::MemoryManager::without_embedding(db_path.to_str().unwrap(), 2000, None)
                .unwrap(),
        ));
        let agverse_path = dir.path().join("agverse.md");
        tokio::fs::write(&agverse_path, "# User Preferences\n")
            .await
            .unwrap();

        // 1. Add two durable facts
        let batch1 = repository.load_pending_batch("s1", 20).unwrap().unwrap();
        let claim1 = repository.try_claim("s1", 2100).unwrap().unwrap();
        persist_reflection_output(
            &memory,
            &repository,
            &batch1,
            &claim1,
            &agverse_path,
            ReflectionOutput {
                summary: "Initial preferences".into(),
                facts: vec![],
                operations: vec![
                    MemoryPatchOp {
                        op: "add".into(),
                        target_id: None,
                        section: Some("User Preferences".into()),
                        text: Some("Use npm for JS projects".into()),
                        reason: Some("stated preference".into()),
                    },
                    MemoryPatchOp {
                        op: "add".into(),
                        target_id: None,
                        section: Some("User Preferences".into()),
                        text: Some("Always reply in Chinese".into()),
                        reason: Some("language rule".into()),
                    },
                ],
            },
        )
        .await
        .unwrap();

        let active = list_durable_facts(storage.clone(), 50).unwrap();
        assert_eq!(active.len(), 2);
        let npm_fact = active
            .iter()
            .find(|f| f.content.contains("npm"))
            .unwrap()
            .clone();
        let zh_fact = active
            .iter()
            .find(|f| f.content.contains("Chinese"))
            .unwrap()
            .clone();

        // Pin the language rule so background reflection cannot silently overwrite it
        assert!(set_fact_pinned(storage.clone(), &zh_fact.short_id, true).unwrap());

        // 2. Semantic UPDATE on unpinned npm -> pnpm AND attempted UPDATE on pinned Chinese -> English
        recall
            .store(
                "s1",
                "user",
                "Switch to pnpm; write this email in English",
                None,
            )
            .unwrap();
        let batch2 = repository.load_pending_batch("s1", 20).unwrap().unwrap();
        let claim2 = repository.try_claim("s1", 2100).unwrap().unwrap();
        persist_reflection_output(
            &memory,
            &repository,
            &batch2,
            &claim2,
            &agverse_path,
            ReflectionOutput {
                summary: "Switched package manager".into(),
                facts: vec![],
                operations: vec![
                    MemoryPatchOp {
                        op: "update".into(),
                        target_id: Some(npm_fact.short_id.clone()),
                        section: Some("User Preferences".into()),
                        text: Some("Use pnpm for JS projects".into()),
                        reason: Some("User switched from npm to pnpm".into()),
                    },
                    MemoryPatchOp {
                        op: "update".into(),
                        target_id: Some(zh_fact.short_id.clone()),
                        section: Some("User Preferences".into()),
                        text: Some("Always reply in English".into()),
                        reason: Some("One-off email".into()),
                    },
                ],
            },
        )
        .await
        .unwrap();

        let md_after = tokio::fs::read_to_string(&agverse_path).await.unwrap();
        assert!(md_after.contains("Use pnpm for JS projects"));
        assert!(!md_after.contains("Use npm for JS projects"));
        // Pinned fact MUST remain untouched
        assert!(md_after.contains("Always reply in Chinese"));
        assert!(!md_after.contains("Always reply in English"));

        let changes = list_memory_changes(storage.clone(), 20).unwrap();
        let update_change = changes.iter().find(|c| c.action == "update").unwrap();
        let conflict = changes
            .iter()
            .find(|c| c.action == "conflict_pinned")
            .unwrap();
        assert_eq!(repository.status().unwrap().pinned_conflicts, 1);

        // 3. Dismiss pinned conflict (keep pinned fact)
        assert!(
            resolve_pinned_conflict_at(storage.clone(), &conflict.id, false, Some(&agverse_path))
                .unwrap()
        );
        assert_eq!(repository.status().unwrap().pinned_conflicts, 0);

        // 4. Undo the unpinned update (pnpm -> restores npm!)
        assert!(
            undo_memory_change_at(storage.clone(), &update_change.id, Some(&agverse_path)).unwrap()
        );
        let md_undone = tokio::fs::read_to_string(&agverse_path).await.unwrap();
        assert!(md_undone.contains("Use npm for JS projects"));
        assert!(!md_undone.contains("Use pnpm for JS projects"));
    }

    #[test]
    fn skip_backlog_advances_all_pending_cursors() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("memory.db");
        let storage = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();
        let recall = crate::memory::recall::RecallMemory::without_embedding(storage.clone());
        for i in 0..5 {
            recall
                .store("s1", "user", &format!("msg {i}"), None)
                .unwrap();
        }
        assert_eq!(
            reflection_status(storage.clone()).unwrap().pending_messages,
            5
        );
        let skipped = skip_reflection_backlog(storage.clone()).unwrap();
        assert_eq!(skipped, 5);
        assert_eq!(reflection_status(storage).unwrap().pending_messages, 0);
    }

    #[test]
    fn reenabling_reflection_clears_disabled_status_even_with_zero_pending() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("memory.db");
        let storage = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();
        let repository = ReflectionRepository::new(storage.clone());
        repository.enable().unwrap();
        repository.ensure_pending("s1").unwrap();

        disable_reflection(storage.clone()).unwrap();
        assert_eq!(repository.status().unwrap().status, "disabled");

        // Re-enable with zero pending messages: status must become 'idle', not stay 'disabled'
        repository.enable().unwrap();
        assert_eq!(repository.status().unwrap().status, "idle");
        // And previously disabled session must be claimable again
        assert!(repository.try_claim("s1", 2100).unwrap().is_some());
    }
}
