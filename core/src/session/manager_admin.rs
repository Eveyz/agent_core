use crate::types::Message;
use anyhow::Result;
use chrono::Utc;
use rusqlite::OptionalExtension;

use super::artifacts::{meta_modified_rfc3339, scan_session_artifacts_dir};
use super::cache::*;
use super::manager::SessionManager;
use super::snapshot::*;
use super::types::*;

impl SessionManager {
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

    /// Ensure the dedicated persistent chat session (`session_type = 'cron'`) for a
    /// scheduled job exists under `project_id` and syncs its title, project, cwd, and model.
    pub fn ensure_cron_session(
        &self,
        session_id: &str,
        project_id: &str,
        cwd: &str,
        model_used: &str,
        title: &str,
    ) -> Result<()> {
        let mut db = self.storage.conn();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();
        let exists: bool = tx
            .prepare_cached("SELECT 1 FROM sessions WHERE id = ?1")?
            .exists(rusqlite::params![session_id])?;
        if exists {
            tx.execute(
                "UPDATE sessions \
                 SET title = ?1, project_id = ?2, cwd = ?3, model_used = ?4, \
                     session_type = 'cron', updated_at = ?5 \
                 WHERE id = ?6",
                rusqlite::params![title, project_id, cwd, model_used, now, session_id],
            )?;
        } else {
            tx.execute(
                "INSERT INTO sessions \
                 (id, title, start_time, message_count, prompt_count, cwd, model_used, \
                  parent_session_id, session_type, project_id, mode, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, 0, 0, ?4, ?5, '', 'cron', ?6, 'build', ?3, ?3)",
                rusqlite::params![session_id, title, now, cwd, model_used, project_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Update an existing cron session's title and project if it has already been created.
    /// Returns `true` if a session row existed and was updated.
    pub fn sync_cron_session_metadata(
        &self,
        session_id: &str,
        project_id: &str,
        cwd: &str,
        title: &str,
    ) -> Result<bool> {
        let db = self.storage.conn();
        let now = Utc::now().to_rfc3339();
        let changed = db.execute(
            "UPDATE sessions \
             SET title = ?1, project_id = ?2, cwd = ?3, session_type = 'cron', updated_at = ?4 \
             WHERE id = ?5",
            rusqlite::params![title, project_id, cwd, now, session_id],
        )?;
        Ok(changed > 0)
    }

    /// Atomically append a scheduled run's turn messages onto the job's single dedicated
    /// chat session in O(delta) time & RAM while anchoring the session's `model_window`
    /// checkpoint to ONLY the latest turn (so the user sees full chronological history
    /// without blowing up LLM context or reloading historical runs).
    pub fn append_cron_turn(
        &self,
        session_id: &str,
        project_id: &str,
        cwd: &str,
        model_used: &str,
        title: &str,
        turn_messages: &[Message],
    ) -> Result<()> {
        let _guard = self.cron_append_lock.lock();
        self.ensure_cron_session(session_id, project_id, cwd, model_used, title)?;
        if turn_messages.is_empty() {
            return Ok(());
        }

        let mut db = self.storage.conn();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();

        let data_version: i64 = tx
            .query_row("PRAGMA data_version", [], |row| row.get(0))
            .unwrap_or(0);
        let (db_count, db_max_idx, db_max_row_id): (usize, i64, i64) = tx
            .prepare_cached(
                "SELECT COUNT(*), COALESCE(MAX(msg_index), -1), COALESCE(MAX(id), 0) \
                 FROM session_messages WHERE session_id = ?1",
            )?
            .query_row(rusqlite::params![session_id], |row| {
                Ok((row.get::<_, i64>(0)? as usize, row.get(1)?, row.get(2)?))
            })?;

        // Fast path: reuse rolling SHA-256 + prefix rows from `prefix_cache` without
        // reading historical rows from SQLite. Cold fallback: stream rows one-by-one
        // in O(1) RAM to reconstruct the rolling SHA-256 once.
        let mut cached_rows: Vec<CachedSessionRow> = Vec::new();
        let mut hasher_opt: Option<IncrementalTranscriptHasher> = None;
        if db_count == 0 {
            hasher_opt = Some(IncrementalTranscriptHasher::new());
        } else if db_max_idx == db_count as i64 - 1 {
            let mut cache = self.prefix_cache.lock();
            if let Some(entry) = cache.touch_get(session_id)
                && entry.data_version == data_version
                && entry.db_max_row_id == db_max_row_id
                && entry.rows.len() == db_count
                && let Some(ref h) = entry.transcript_hasher
                && h.count() == db_count
            {
                hasher_opt = Some(h.clone());
                cached_rows = entry
                    .rows
                    .iter()
                    .map(|r| CachedSessionRow {
                        prompt_id: r.prompt_id.clone(),
                        weak_arc: r.weak_arc.clone(),
                        digest: r.digest,
                    })
                    .collect();
            }
        }

        let mut hasher = if let Some(h) = hasher_opt {
            h
        } else {
            let mut h = IncrementalTranscriptHasher::new();
            let mut stmt = tx.prepare_cached(
                "SELECT COALESCE(prompt_id, ''), role, COALESCE(content, ''), \
                        COALESCE(tool_calls, 'null'), COALESCE(tool_call_id, ''), \
                        COALESCE(name, ''), COALESCE(model, ''), COALESCE(metadata, 'null') \
                 FROM session_messages WHERE session_id = ?1 ORDER BY msg_index ASC",
            )?;
            let mut rows = stmt.query(rusqlite::params![session_id])?;
            while let Some(row) = rows.next()? {
                let prompt_id: String = row.get(0)?;
                let role_str: String = row.get(1)?;
                let content: String = row.get(2)?;
                let tool_calls_json: String = row.get(3)?;
                let tool_call_id: String = row.get(4)?;
                let name: String = row.get(5)?;
                let model: String = row.get(6)?;
                let metadata_json: String = row.get(7)?;
                let digest = compute_row_digest_from_cols(
                    &prompt_id,
                    &role_str,
                    &content,
                    &tool_calls_json,
                    &tool_call_id,
                    &name,
                    &model,
                    &metadata_json,
                );
                let msg = Self::decode_row_to_message(
                    &role_str,
                    content,
                    &tool_calls_json,
                    tool_call_id,
                    name,
                    model,
                    &metadata_json,
                );
                h.push(&msg)?;
                cached_rows.push(CachedSessionRow {
                    prompt_id,
                    weak_arc: None,
                    digest,
                });
            }
            h
        };

        let next_turn_index: i64 = tx
            .prepare_cached(
                "SELECT COALESCE(MAX(turn_index), -1) + 1 FROM prompts WHERE session_id = ?1",
            )?
            .query_row(rusqlite::params![session_id], |row| row.get(0))?;

        let turn_ranges = Self::split_into_prompt_ranges(turn_messages);
        let mut msg_prompt_ids: Vec<String> = Vec::with_capacity(turn_messages.len());
        for (offset, range) in turn_ranges.iter().enumerate() {
            let pid = uuid::Uuid::new_v4().to_string();
            let turn_idx = next_turn_index + offset as i64;
            let prompt_model = turn_messages[range.clone()]
                .iter()
                .find_map(|m| m.model.as_deref())
                .unwrap_or(model_used);
            tx.prepare_cached(
                "INSERT INTO prompts (id, session_id, turn_index, model, status, started_at, ended_at, created_at) \
                 VALUES (?1, ?2, ?3, ?4, 'completed', ?5, ?5, ?5)",
            )?
            .execute(rusqlite::params![pid, session_id, turn_idx, prompt_model, now])?;
            for _ in range.clone() {
                msg_prompt_ids.push(pid.clone());
            }
        }

        let start_msg_idx = if db_max_idx >= 0 {
            (db_max_idx + 1) as usize
        } else {
            0
        };
        {
            let mut insert_stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO session_messages \
                 (session_id, prompt_id, msg_index, role, content, tool_calls, tool_call_id, name, model, metadata, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?;
            for (offset, msg) in turn_messages.iter().enumerate() {
                let global_idx = start_msg_idx + offset;
                let prompt_id = msg_prompt_ids[offset].as_str();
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
                    session_id,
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
                hasher.push(msg)?;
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
                cached_rows.push(CachedSessionRow {
                    prompt_id: prompt_id.to_string(),
                    weak_arc: None,
                    digest,
                });
            }
        }

        let total_msg_count = db_count + turn_messages.len();
        let total_prompt_count = (next_turn_index as usize) + turn_ranges.len();
        tx.prepare_cached(
            "UPDATE sessions \
             SET message_count = ?1, prompt_count = ?2, updated_at = ?3, end_time = ?3, \
                 cwd = ?4, model_used = ?5, project_id = ?6, title = ?7, session_type = 'cron', \
                 usage_snapshot_json = '' \
             WHERE id = ?8",
        )?
        .execute(rusqlite::params![
            total_msg_count as u32,
            total_prompt_count as u32,
            now,
            cwd,
            model_used,
            project_id,
            title,
            session_id
        ])?;

        // Anchor the model window checkpoint to ONLY the latest scheduled run.
        let source_prefix_sha256 = hasher.finalize_hex();
        let messages_json = serde_json::to_string(&SnapshotMessagesRef(turn_messages))?;
        tx.prepare_cached(
            "INSERT INTO session_model_windows
                (session_id, source_message_count, source_prefix_sha256, model_id, messages_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(session_id) DO UPDATE SET
                source_message_count = excluded.source_message_count,
                source_prefix_sha256 = excluded.source_prefix_sha256,
                model_id = excluded.model_id,
                messages_json = excluded.messages_json,
                updated_at = excluded.updated_at",
        )?
        .execute(rusqlite::params![
            session_id,
            total_msg_count as i64,
            source_prefix_sha256,
            model_used,
            messages_json,
            now
        ])?;

        let new_max_row_id: i64 = tx
            .prepare_cached(
                "SELECT COALESCE(MAX(id), 0) FROM session_messages WHERE session_id = ?1",
            )?
            .query_row(rusqlite::params![session_id], |row| row.get(0))?;

        tx.commit()?;
        self.hot_cache.lock().invalidate(session_id);

        if cached_rows.len() == total_msg_count && hasher.count() == total_msg_count {
            self.prefix_cache.lock().put(
                session_id.to_string(),
                CachedSessionPrefix {
                    data_version,
                    db_max_row_id: new_max_row_id,
                    rows: cached_rows,
                    transcript_hasher: Some(hasher),
                    last_used: 0,
                },
            );
        } else {
            self.prefix_cache.lock().invalidate(session_id);
        }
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
        let db = self.storage.read_conn();
        let raw: Option<String> = db
            .prepare_cached("SELECT COALESCE(active_skills, '[]') FROM sessions WHERE id = ?1")?
            .query_row(rusqlite::params![session_id], |row| row.get(0))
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
        self.delete_returning_recall_ids_with_agverse_path(
            session_id,
            &crate::paths::get_global_agverse_md_path(),
        )
    }

    pub(super) fn delete_returning_recall_ids_with_agverse_path(
        &self,
        session_id: &str,
        agverse_path: &std::path::Path,
    ) -> Result<(bool, Vec<String>)> {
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
            if let Ok((_, child_recall_ids)) =
                self.delete_returning_recall_ids_with_agverse_path(child_id, agverse_path)
            {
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
        let mut agverse_edit = crate::memory::reflection::remove_facts_from_agverse_at_path(
            self.storage.clone(),
            agverse_path.to_path_buf(),
            &reflected_facts,
        )?;
        // Scope `db` (`parking_lot::MutexGuard`) tightly around the transaction so it is
        // ALWAYS released before `agverse_edit.finish()` (which acquires `self.storage.conn()`
        // and would self-deadlock on the non-reentrant mutex!) and before filesystem/worktree cleanup.
        let changed = {
            let mut db = self.storage.conn();
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            {
                let mut stmt = tx.prepare("SELECT id FROM recall_memory WHERE session_id = ?1")?;
                let rows =
                    stmt.query_map(rusqlite::params![session_id], |row| row.get::<_, String>(0))?;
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
            // Clean up A2A agent messaging rows that reference `agent_conversations`
            // without `ON DELETE CASCADE`, so deleting a session backing an agent
            // conversation never fails with `FOREIGN KEY constraint failed`.
            tx.execute(
                "DELETE FROM agent_message_tasks WHERE recipient_conversation_id IN \
                 (SELECT id FROM agent_conversations WHERE session_id = ?1) \
                 OR message_id IN (SELECT id FROM agent_messages WHERE source_conversation_id IN \
                 (SELECT id FROM agent_conversations WHERE session_id = ?1) \
                 OR target_conversation_id IN (SELECT id FROM agent_conversations WHERE session_id = ?1)) \
                 OR output_message_id IN (SELECT id FROM agent_messages WHERE source_conversation_id IN \
                 (SELECT id FROM agent_conversations WHERE session_id = ?1) \
                 OR target_conversation_id IN (SELECT id FROM agent_conversations WHERE session_id = ?1))",
                rusqlite::params![session_id],
            )?;
            tx.execute(
                "DELETE FROM agent_swarm_messages WHERE message_id IN \
                 (SELECT id FROM agent_messages WHERE source_conversation_id IN \
                  (SELECT id FROM agent_conversations WHERE session_id = ?1) \
                  OR target_conversation_id IN (SELECT id FROM agent_conversations WHERE session_id = ?1))",
                rusqlite::params![session_id],
            )?;
            tx.execute(
                "DELETE FROM agent_messages WHERE source_conversation_id IN \
                 (SELECT id FROM agent_conversations WHERE session_id = ?1) \
                 OR target_conversation_id IN (SELECT id FROM agent_conversations WHERE session_id = ?1)",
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
            changed
        }; // `db` lock released here before `agverse_edit.finish()`!
        agverse_edit.finish();
        self.prefix_cache.lock().invalidate(session_id);
        self.hot_cache.lock().invalidate(session_id);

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
        if session_dir.exists()
            && let Err(e) = std::fs::remove_dir_all(&session_dir)
        {
            tracing::warn!(path = %session_dir.display(), error = %e, "Failed to delete session directory");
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
        crate::workspace_isolation::list_workspace_changes(
            kind,
            &workspace,
            &meta_dir,
            base_override,
        )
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
            anyhow::bail!(
                "session is running directly in the project directory; nothing to apply back"
            );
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
            scan_session_artifacts_dir(
                session_id,
                &artifacts_dir,
                &artifacts_dir,
                &mut by_path,
                200,
            );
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
    pub(super) fn auto_title_items<M: SessionMsgRef>(messages: &[M]) -> String {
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
