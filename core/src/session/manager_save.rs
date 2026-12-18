use crate::types::Message;
use anyhow::Result;
use chrono::Utc;
use rusqlite::OptionalExtension;
use std::collections::HashMap;
use std::sync::Arc;

use super::artifacts::SubagentResultLike;
use super::cache::*;
use super::manager::{SessionManager, SubagentLineage};
use super::snapshot::*;

impl SessionManager {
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
        self.save_canonical_transcript(session_id, &messages)?;
        let _ = self.clear_usage_snapshot(session_id);
        Ok(())
    }

    /// Persist a lightweight `ContextUsageSnapshot` JSON blob on the `sessions`
    /// row so idle `get_context_usage` reads <2 KB in <0.2ms without loading
    /// the full transcript or constructing a `ToolRegistry`.
    /// Intentionally leaves `updated_at` untouched so sidebar ordering doesn't jump.
    pub fn save_usage_snapshot(
        &self,
        session_id: &str,
        snapshot: &crate::context::ContextUsageSnapshot,
    ) -> Result<()> {
        let json = serde_json::to_string(snapshot)?;
        let db = self.storage.conn();
        db.prepare_cached("UPDATE sessions SET usage_snapshot_json = ?1 WHERE id = ?2")?
            .execute(rusqlite::params![json, session_id])?;
        Ok(())
    }

    /// Clear cached idle context usage (e.g. after rewind or cron append) so
    /// the next query recomputes accurately.
    pub fn clear_usage_snapshot(&self, session_id: &str) -> Result<()> {
        let db = self.storage.conn();
        db.prepare_cached("UPDATE sessions SET usage_snapshot_json = '' WHERE id = ?1")?
            .execute(rusqlite::params![session_id])?;
        Ok(())
    }

    /// Load the cached `ContextUsageSnapshot` for an idle session (read pool).
    pub fn load_usage_snapshot(
        &self,
        session_id: &str,
    ) -> Result<Option<crate::context::ContextUsageSnapshot>> {
        let db = self.storage.read_conn();
        let raw: Option<String> = db
            .prepare_cached("SELECT COALESCE(usage_snapshot_json, '') FROM sessions WHERE id = ?1")?
            .query_row(rusqlite::params![session_id], |row| row.get(0))
            .optional()?;
        let Some(json) = raw.filter(|s| !s.trim().is_empty()) else {
            return Ok(None);
        };
        Ok(serde_json::from_str(&json).ok())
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
                    session_id, title, now, cwd, parent, project_id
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
    pub(super) fn save_full(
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
    pub(super) fn save_full_impl<M: SessionMsgRef>(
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
        // Split messages into prompt ranges before touching `sessions` so
        // `prompt_count` is written in a single INSERT/UPDATE statement.
        let prompt_ranges = Self::split_into_prompt_ranges(messages);
        let prompt_count = prompt_ranges.len() as u32;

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
                    rusqlite::params![msg_count, prompt_count, now, now, cwd, model_used, id],
                )?;
            } else {
                tx.execute(
                    "UPDATE sessions SET message_count = ?1, prompt_count = ?2, updated_at = ?3, cwd = ?4, model_used = ?5 WHERE id = ?6",
                    rusqlite::params![msg_count, prompt_count, now, cwd, model_used, id],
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
            let norm_type = if session_type.is_empty() {
                "main"
            } else {
                session_type
            };
            tx.execute(
                "INSERT INTO sessions (id, title, start_time, message_count, prompt_count, cwd, model_used, parent_session_id, session_type, project_id, mode, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)",
                rusqlite::params![new_id, title, now, msg_count, prompt_count, cwd, model_used, parent, norm_type, proj, "build", now],
            )?;
            new_id
        };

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
        // Guard against `binding_prompt_id` colliding with an earlier turn_index
        // (e.g. if a Run appended a second non-steer User message): move `bound`
        // to `last_prompt_idx` cleanly without leaving a `turn_index` gap or
        // assigning `bound` to two different prompt ranges.
        if let Some(bound) = binding_prompt_id
            && !prompt_ranges.is_empty()
        {
            let earlier_slot = existing_prompts
                .iter()
                .find(|&(&tidx, (pid, _))| tidx < last_prompt_idx as i64 && pid == bound)
                .map(|(&tidx, _)| tidx);
            if let Some(slot) = earlier_slot {
                // Free the earlier slot's UNIQUE(session_id, turn_index) before
                // assigning a fresh completed prompt row to `slot`.
                tx.execute(
                    "UPDATE prompts SET turn_index = ?1 WHERE id = ?2",
                    rusqlite::params![-(slot + 1), bound],
                )?;
                existing_prompts.remove(&slot);
            }
        }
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
                    if let Some((existing, _)) = existing_prompt
                        && existing != bound
                    {
                        tx.execute(
                            "DELETE FROM prompts WHERE id = ?1",
                            rusqlite::params![existing],
                        )?;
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
        let (db_count, db_max_idx, db_max_row_id, db_min_row_id): (usize, i64, i64, i64) = if exists
        {
            tx.prepare_cached(
                "SELECT COUNT(*), COALESCE(MAX(msg_index), -1), \
                            COALESCE(MAX(id), 0), COALESCE(MIN(id), 0) \
                     FROM session_messages WHERE session_id = ?1",
            )?
            .query_row(rusqlite::params![id], |row| {
                Ok((
                    row.get::<_, i64>(0)? as usize,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                ))
            })?
        } else {
            (0, -1, 0, 0)
        };

        let mut cached_prefix_rows: Vec<CachedSessionRow> = Vec::new();
        let mut cached_hasher: Option<IncrementalTranscriptHasher> = None;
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
                        || cached_row.digest
                            == compute_row_digest_from_msg(prompt_id, item.as_message())
                    {
                        diff += 1;
                    } else {
                        break;
                    }
                }
                first_diff = Some(diff);
                has_stale_tail = db_count > diff;
                if !has_stale_tail
                    && let Some(ref prev_hasher) = entry.transcript_hasher
                    && prev_hasher.count() == diff
                {
                    cached_hasher = Some(prev_hasher.clone());
                }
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
            cached_hasher = Some(IncrementalTranscriptHasher::new());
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
            let mut cold_hasher = IncrementalTranscriptHasher::new();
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
                        let _ = cold_hasher.push(msg);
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
            if cold_hasher.count() == diff {
                cached_hasher = Some(cold_hasher);
            }
            diff
        };

        if exists && has_stale_tail {
            tx.prepare_cached(
                "DELETE FROM session_messages WHERE session_id = ?1 AND msg_index >= ?2",
            )?
            .execute(rusqlite::params![id, first_diff as i64])?;
            // Immediately drop any invalidated model-window checkpoint on a
            // rewound/rewritten branch so overflow pages are freed promptly.
            if model_window_checkpoint.is_none() {
                tx.prepare_cached(
                    "DELETE FROM session_model_windows WHERE session_id = ?1 AND source_message_count > ?2",
                )?
                .execute(rusqlite::params![id, first_diff as i64])?;
            }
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
                if let Some(ref mut hasher) = cached_hasher {
                    let _ = hasher.push(msg);
                }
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

        let (new_max_row_id, new_min_row_id): (i64, i64) = if cached_prefix_rows.is_empty() {
            (0, 0)
        } else if first_diff == messages.len() && !has_stale_tail {
            (db_max_row_id, db_min_row_id)
        } else {
            tx.prepare_cached(
                "SELECT COALESCE(MAX(id), 0), COALESCE(MIN(id), 0) \
                 FROM session_messages WHERE session_id = ?1",
            )?
            .query_row(rusqlite::params![id], |row| Ok((row.get(0)?, row.get(1)?)))?
        };

        // Commit the transaction. If we crash before this point, everything
        // is rolled back automatically by SQLite (WAL mode).
        tx.commit()?;

        // Update bounded in-memory prefix cache & hot-session cache only after commit succeeds.
        if cached_prefix_rows.len() == messages.len() {
            let final_hasher = cached_hasher.filter(|h| h.count() == messages.len());
            let hot_arc_msgs: Option<Vec<Arc<Message>>> =
                if final_hasher.is_some() && !messages.is_empty() {
                    let collected: Vec<Arc<Message>> =
                        messages.iter().filter_map(|m| m.to_arc()).collect();
                    (collected.len() == messages.len()).then_some(collected)
                } else {
                    None
                };
            if let (Some(arc_msgs), Some(h)) = (hot_arc_msgs, &final_hasher) {
                self.hot_cache.lock().put(
                    id.clone(),
                    HotSessionEntry {
                        msg_count: arc_msgs.len(),
                        max_msg_index: arc_msgs.len() as i64 - 1,
                        max_row_id: new_max_row_id,
                        min_row_id: new_min_row_id,
                        messages: arc_msgs,
                        hasher: h.clone(),
                        last_used: 0,
                    },
                );
            } else {
                self.hot_cache.lock().invalidate(&id);
            }
            self.prefix_cache.lock().put(
                id.clone(),
                CachedSessionPrefix {
                    data_version,
                    db_max_row_id: new_max_row_id,
                    rows: cached_prefix_rows,
                    transcript_hasher: final_hasher,
                    last_used: 0,
                },
            );
        } else {
            self.prefix_cache.lock().invalidate(&id);
            self.hot_cache.lock().invalidate(&id);
        }

        Ok(id)
    }

    /// Split a flat message list into prompt index ranges.
    /// Each group starts with a non-steer User message and includes all subsequent
    /// messages (including `[USER STEER MID-RUN]` injections) until the next User
    /// message (or end of list).
    pub(super) fn split_into_prompt_ranges<M: SessionMsgRef>(
        messages: &[M],
    ) -> Vec<std::ops::Range<usize>> {
        const STEER_PREFIX: &str = "[USER STEER MID-RUN]";
        let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
        let mut start = 0usize;

        for (idx, item) in messages.iter().enumerate() {
            let msg = item.as_message();
            let is_mid_run_steer = msg
                .content
                .as_deref()
                .is_some_and(|c| c.starts_with(STEER_PREFIX));
            if msg.role == crate::types::Role::User && !is_mid_run_steer && idx > start {
                ranges.push(start..idx);
                start = idx;
            }
        }
        if start < messages.len() {
            ranges.push(start..messages.len());
        }

        ranges
    }

    pub(super) fn split_into_prompts(messages: &[Message]) -> Vec<Vec<&Message>> {
        Self::split_into_prompt_ranges(messages)
            .into_iter()
            .map(|r| messages[r].iter().collect())
            .collect()
    }

    // ── List ────────────────────────────────────────────────────────
}
