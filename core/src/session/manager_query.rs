use crate::types::Message;
use anyhow::Result;
use std::sync::Arc;

use super::cache::*;
use super::manager::SessionManager;
use super::rows::{META_SELECT, row_to_meta};
use super::snapshot::*;
use super::types::*;

impl SessionManager {
    /// List all sessions, newest first.
    /// `include_archived`: if false, skips archived sessions.
    /// Always excludes `session_type='subagent'` child transcripts.
    pub fn list(&self, include_archived: bool) -> Result<Vec<SessionMeta>> {
        let db = self.storage.read_conn();
        let sql = if include_archived {
            format!(
                "{META_SELECT} WHERE session_type != 'subagent' \
                 ORDER BY updated_at DESC LIMIT 200"
            )
        } else {
            format!(
                "{META_SELECT} WHERE archived = 0 AND session_type != 'subagent' \
                 ORDER BY updated_at DESC LIMIT 200"
            )
        };

        let mut stmt = db.prepare_cached(&sql)?;
        let rows = stmt.query_map([], row_to_meta)?;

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
             AND session_type != 'subagent' \
             ORDER BY updated_at DESC LIMIT ?2"
        );
        let mut stmt = db.prepare_cached(&sql)?;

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
        let mut stmt = db.prepare_cached(&sql)?;

        let mut rows = stmt.query_map(rusqlite::params![session_id], row_to_meta)?;

        match rows.next() {
            Some(Ok(meta)) => Ok(Some(meta)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    /// Get the project ID associated with a session.
    pub fn get_project_id(&self, session_id: &str) -> Result<Option<String>> {
        let db = self.storage.read_conn();
        let mut stmt = db.prepare_cached("SELECT project_id FROM sessions WHERE id = ?1")?;
        let mut rows =
            stmt.query_map(rusqlite::params![session_id], |row| row.get::<_, String>(0))?;
        match rows.next() {
            Some(Ok(proj_id)) => Ok(Some(proj_id)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    pub(super) fn decode_row_to_message(
        role_str: &str,
        content: String,
        tool_calls_json: &str,
        tool_call_id: String,
        name: String,
        model: String,
        metadata_json: &str,
    ) -> Message {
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

        Message {
            role: crate::types::Role::from_str(role_str),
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
        }
    }

    /// UI-optimized row decoder: strips `_reasoning` without deserializing
    /// opaque provider blobs, and keeps `_images` in `metadata` directly (avoiding
    /// split + re-embed JSON round-trips on Tauri resume).
    pub(super) fn decode_row_to_ui_message(
        role_str: &str,
        content: String,
        tool_calls_json: &str,
        tool_call_id: String,
        name: String,
        model: String,
        metadata_json: &str,
    ) -> Message {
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

        let metadata: Option<serde_json::Value> = {
            let trimmed = metadata_json.trim();
            if trimmed.is_empty() || trimmed == "null" || trimmed == "{}" {
                None
            } else {
                serde_json::from_str::<serde_json::Value>(trimmed)
                    .ok()
                    .filter(|value| !value.is_null())
                    .and_then(|mut value| {
                        if let Some(obj) = value.as_object_mut() {
                            obj.remove(REASONING_METADATA_KEY);
                            if obj.is_empty() {
                                return None;
                            }
                            if obj.len() == 1 && obj.contains_key("_value") {
                                return obj.remove("_value");
                            }
                        }
                        Some(value)
                    })
            }
        };

        Message {
            role: crate::types::Role::from_str(role_str),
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
            reasoning: None,
            images: None,
        }
    }

    /// Keyset-paginated session resume for the desktop UI.
    ///
    /// - Initial load (`before_turn_index == None`): returns the last `limit`
    ///   prompts with full messages plus lightweight `prompt_headers` for ALL
    ///   prompts (so Overview/Plans/Subagents have full prompt titles/order
    ///   without transferring megabytes of old tool outputs).
    /// - Older page (`before_turn_index == Some(cursor)`): returns up to `limit`
    ///   prompts with `turn_index < cursor` in chronological order (`O(page)` via
    ///   `idx_session_msgs_prompt`).
    pub fn resume_page(
        &self,
        session_id: &str,
        before_turn_index: Option<u32>,
        limit: usize,
    ) -> Result<Option<SessionPage>> {
        if before_turn_index.is_none() {
            self.commit_snapshot(session_id)?;
        }
        let meta = match self.get_meta(session_id)? {
            Some(m) => m,
            None => return Ok(None),
        };
        let page_limit = limit.clamp(1, 200);

        let db = self.storage.read_conn();
        let (mut page_prompts, total_prompts, has_more, prompt_headers) = match before_turn_index {
            None => {
                // Initial tail load: fetch lightweight headers for all prompts in ONE query
                // (subquery hits `idx_session_msgs_prompt(session_id, prompt_id, msg_index)`).
                let mut hdr_stmt = db.prepare_cached(
                    "SELECT p.id, p.session_id, p.turn_index, p.model, p.status, p.token_usage, \
                            p.started_at, p.ended_at, p.created_at, \
                            COALESCE(( \
                                SELECT SUBSTR(sm.content, 1, 160) \
                                FROM session_messages sm \
                                WHERE sm.session_id = p.session_id \
                                  AND sm.prompt_id = p.id \
                                  AND sm.role = 'user' \
                                ORDER BY sm.msg_index ASC \
                                LIMIT 1 \
                            ), '') \
                     FROM prompts p \
                     WHERE p.session_id = ?1 \
                     ORDER BY p.turn_index ASC",
                )?;
                let mut all_prompts: Vec<Prompt> = Vec::new();
                let mut headers: Vec<PromptHeader> = Vec::new();
                let rows = hdr_stmt.query_map(rusqlite::params![session_id], |row| {
                    let token_str: String = row.get(5)?;
                    let preview_raw: String = row.get(9)?;
                    let prompt = Prompt {
                        id: row.get(0)?,
                        session_id: row.get(1)?,
                        turn_index: row.get::<_, i64>(2)? as u32,
                        model: row.get(3)?,
                        status: row.get(4)?,
                        token_usage: serde_json::from_str(&token_str)
                            .unwrap_or(serde_json::json!({})),
                        started_at: row.get(6)?,
                        ended_at: row.get(7)?,
                        created_at: row.get(8)?,
                        messages: Vec::new(),
                    };
                    Ok((prompt, preview_raw))
                })?;
                for row in rows {
                    let (prompt, preview_raw) = row?;
                    let user_preview: String = preview_raw
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(120)
                        .collect();
                    headers.push(PromptHeader {
                        id: prompt.id.clone(),
                        session_id: prompt.session_id.clone(),
                        turn_index: prompt.turn_index,
                        model: prompt.model.clone(),
                        status: prompt.status.clone(),
                        started_at: prompt.started_at.clone(),
                        ended_at: prompt.ended_at.clone(),
                        created_at: prompt.created_at.clone(),
                        user_preview,
                    });
                    all_prompts.push(prompt);
                }

                // Legacy fallback: session has messages without rows in `prompts`.
                if all_prompts.is_empty() && meta.message_count > 0 {
                    drop(hdr_stmt);
                    drop(db);
                    let Some(full) = self.resume(session_id)? else {
                        return Ok(None);
                    };
                    let total = full.prompts.len() as u32;
                    let headers: Vec<PromptHeader> = full
                        .prompts
                        .iter()
                        .map(|p| {
                            let preview = p
                                .messages
                                .iter()
                                .find(|m| m.role == crate::types::Role::User)
                                .and_then(|m| m.content.as_deref())
                                .unwrap_or("")
                                .split_whitespace()
                                .collect::<Vec<_>>()
                                .join(" ")
                                .chars()
                                .take(120)
                                .collect();
                            PromptHeader {
                                id: p.id.clone(),
                                session_id: p.session_id.clone(),
                                turn_index: p.turn_index,
                                model: p.model.clone(),
                                status: p.status.clone(),
                                started_at: p.started_at.clone(),
                                ended_at: p.ended_at.clone(),
                                created_at: p.created_at.clone(),
                                user_preview: preview,
                            }
                        })
                        .collect();
                    let start = full.prompts.len().saturating_sub(page_limit);
                    let has_more = start > 0;
                    let page = full.prompts[start..].to_vec();
                    let oldest_turn_index = page.first().map(|p| p.turn_index);
                    return Ok(Some(SessionPage {
                        meta: full.meta,
                        prompts: page,
                        total_prompts: total,
                        has_more,
                        oldest_turn_index,
                        prompt_headers: headers,
                    }));
                }

                let total = all_prompts.len() as u32;
                let start = all_prompts.len().saturating_sub(page_limit);
                let has_more = start > 0;
                let tail = all_prompts.split_off(start);
                (tail, total, has_more, headers)
            }
            Some(cursor) => {
                // Fetch `page_limit + 1` descending so we know `has_more` without a COUNT query.
                let mut stmt = db.prepare_cached(
                    "SELECT id, session_id, turn_index, model, status, token_usage, \
                            started_at, ended_at, created_at \
                     FROM prompts \
                     WHERE session_id = ?1 AND turn_index < ?2 \
                     ORDER BY turn_index DESC \
                     LIMIT ?3",
                )?;
                let mut fetched: Vec<Prompt> = stmt
                    .query_map(
                        rusqlite::params![session_id, cursor as i64, (page_limit + 1) as i64],
                        |row| {
                            let token_str: String = row.get(5)?;
                            Ok(Prompt {
                                id: row.get(0)?,
                                session_id: row.get(1)?,
                                turn_index: row.get::<_, i64>(2)? as u32,
                                model: row.get(3)?,
                                status: row.get(4)?,
                                token_usage: serde_json::from_str(&token_str)
                                    .unwrap_or(serde_json::json!({})),
                                started_at: row.get(6)?,
                                ended_at: row.get(7)?,
                                created_at: row.get(8)?,
                                messages: Vec::new(),
                            })
                        },
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let has_more = fetched.len() > page_limit;
                if has_more {
                    fetched.truncate(page_limit);
                }
                fetched.reverse();
                let total = meta.prompt_count.max(fetched.len() as u32);
                (fetched, total, has_more, Vec::new())
            }
        };

        // Load messages ONLY for prompts in this page via `idx_session_msgs_prompt`.
        if !page_prompts.is_empty() {
            let mut msg_stmt = db.prepare_cached(
                "SELECT role, content, tool_calls, tool_call_id, name, model, metadata \
                 FROM session_messages \
                 WHERE session_id = ?1 AND prompt_id = ?2 \
                 ORDER BY msg_index ASC",
            )?;
            for prompt in &mut page_prompts {
                let msgs = msg_stmt
                    .query_map(rusqlite::params![session_id, &prompt.id], |row| {
                        let role_str: String = row.get(0)?;
                        let content: String = row.get(1)?;
                        let tool_calls_json: String = row.get(2)?;
                        let tool_call_id: String = row.get(3)?;
                        let name: String = row.get(4)?;
                        let model: String = row.get(5)?;
                        let metadata_json: String = row.get(6)?;
                        Ok(Self::decode_row_to_ui_message(
                            &role_str,
                            content,
                            &tool_calls_json,
                            tool_call_id,
                            name,
                            model,
                            &metadata_json,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                prompt.messages = msgs;
            }
        }

        let oldest_turn_index = page_prompts.first().map(|p| p.turn_index);
        Ok(Some(SessionPage {
            meta,
            prompts: page_prompts,
            total_prompts,
            has_more,
            oldest_turn_index,
            prompt_headers,
        }))
    }

    /// Load ONLY the canonical flat message history behind `Arc<Message>` plus
    /// its precomputed rolling SHA-256 hasher, backed by the bounded 4-session
    /// LRU `hot_cache`.
    ///
    /// Compared to [`resume`], this:
    /// - Skips `Prompt` grouping and the `p.messages.clone()` 2x duplication
    ///   when all prompts are completed.
    /// - Hits `hot_cache` in ~0.05ms on consecutive turns (0 SQLite row reads,
    ///   0 JSON parsing, 0 SHA-256 re-hashing, 0 `Message` deep clones).
    /// - Automatically falls back to prompt-aware [`resume`] when any prompt
    ///   has `status != 'completed'` so interrupted-tail sanitization matches
    ///   [`resume`] 100%.
    pub fn resume_messages_arc(&self, session_id: &str) -> Result<Option<LoadedSessionTranscript>> {
        self.commit_snapshot(session_id)?;
        let meta = match self.get_meta(session_id)? {
            Some(m) => m,
            None => return Ok(None),
        };

        let (db_count, db_max_idx, db_max_row_id, db_min_row_id, non_completed_prompts) = {
            let db = self.storage.read_conn();
            let (cnt, max_idx, max_id, min_id): (usize, i64, i64, i64) = db
                .prepare_cached(
                    "SELECT COUNT(*), COALESCE(MAX(msg_index), -1), \
                            COALESCE(MAX(id), 0), COALESCE(MIN(id), 0) \
                     FROM session_messages WHERE session_id = ?1",
                )?
                .query_row(rusqlite::params![session_id], |row| {
                    Ok((
                        row.get::<_, i64>(0)? as usize,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                    ))
                })?;
            if cnt == 0 {
                return Ok(Some(LoadedSessionTranscript {
                    meta,
                    messages: Vec::new(),
                    hasher: IncrementalTranscriptHasher::new(),
                }));
            }
            let non_completed: i64 = db
                .prepare_cached(
                    "SELECT COUNT(*) FROM prompts WHERE session_id = ?1 AND status != 'completed'",
                )?
                .query_row(rusqlite::params![session_id], |row| row.get(0))?;
            (cnt, max_idx, max_id, min_id, non_completed)
        };

        let clean_contiguous = non_completed_prompts == 0 && db_max_idx == db_count as i64 - 1;
        if clean_contiguous {
            if let Some(entry) = self.hot_cache.lock().touch_get(session_id)
                && entry.msg_count == db_count
                && entry.max_msg_index == db_max_idx
                && entry.max_row_id == db_max_row_id
                && entry.min_row_id == db_min_row_id
            {
                return Ok(Some(LoadedSessionTranscript {
                    meta,
                    messages: entry.messages.clone(),
                    hasher: entry.hasher.clone(),
                }));
            }

            // Cold load: stream directly into `Vec<Arc<Message>>` + rolling SHA-256
            // in one pass without building `Prompt` wrappers or cloning messages.
            let (messages, hasher) = {
                let db = self.storage.read_conn();
                let mut stmt = db.prepare_cached(
                    "SELECT role, content, tool_calls, tool_call_id, name, model, metadata \
                     FROM session_messages WHERE session_id = ?1 ORDER BY msg_index ASC",
                )?;
                let mut rows = stmt.query(rusqlite::params![session_id])?;
                let mut messages: Vec<Arc<Message>> = Vec::with_capacity(db_count);
                let mut hasher = IncrementalTranscriptHasher::new();
                while let Some(row) = rows.next()? {
                    let role_str: String = row.get(0)?;
                    let content: String = row.get(1)?;
                    let tool_calls_json: String = row.get(2)?;
                    let tool_call_id: String = row.get(3)?;
                    let name: String = row.get(4)?;
                    let model: String = row.get(5)?;
                    let metadata_json: String = row.get(6)?;
                    let msg = Self::decode_row_to_message(
                        &role_str,
                        content,
                        &tool_calls_json,
                        tool_call_id,
                        name,
                        model,
                        &metadata_json,
                    );
                    hasher.push(&msg)?;
                    messages.push(Arc::new(msg));
                }
                (messages, hasher)
            };

            if messages.len() == db_count {
                self.hot_cache.lock().put(
                    session_id.to_string(),
                    HotSessionEntry {
                        msg_count: db_count,
                        max_msg_index: db_max_idx,
                        max_row_id: db_max_row_id,
                        min_row_id: db_min_row_id,
                        messages: messages.clone(),
                        hasher: hasher.clone(),
                        last_used: 0,
                    },
                );
            }
            return Ok(Some(LoadedSessionTranscript {
                meta,
                messages,
                hasher,
            }));
        }

        // Interrupted / non-contiguous fallback: preserve exact `resume()` sanitization.
        let Some(full) = self.resume(session_id)? else {
            return Ok(None);
        };
        let messages: Vec<Arc<Message>> = full.messages.into_iter().map(Arc::new).collect();
        let hasher = IncrementalTranscriptHasher::from_arc_messages(&messages)?;
        Ok(Some(LoadedSessionTranscript {
            meta: full.meta,
            messages,
            hasher,
        }))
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

                let msg = Self::decode_row_to_message(
                    &role_str,
                    content,
                    &tool_calls_json,
                    tool_call_id,
                    name,
                    model,
                    &metadata_json,
                );
                Ok((idx, msg, prompt_id))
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
            let mut prompt_first_idx: Vec<(i64, Prompt)> = Vec::new();
            for row in prompt_rows {
                let mut prompt = row?;
                let first_idx = if let Some(mut msgs) = messages_by_prompt.remove(&prompt.id) {
                    msgs.sort_by_key(|(idx, _)| *idx);
                    let first = msgs.first().map(|(i, _)| *i).unwrap_or(i64::MAX);
                    prompt.messages = msgs.into_iter().map(|(_, m)| m).collect();
                    first
                } else {
                    i64::MAX
                };
                prompt_first_idx.push((first_idx, prompt));
            }

            // Rescue any orphaned `session_messages` rows whose `prompt_id` no
            // longer has a matching row in `prompts` (never silently drop messages).
            if !messages_by_prompt.is_empty() {
                let mut next_turn_idx = prompt_first_idx
                    .iter()
                    .map(|(_, p)| p.turn_index.saturating_add(1))
                    .max()
                    .unwrap_or(0);
                let mut orphans: Vec<(i64, String, Vec<(i64, Message)>)> = messages_by_prompt
                    .into_iter()
                    .map(|(pid, mut msgs)| {
                        msgs.sort_by_key(|(idx, _)| *idx);
                        let first = msgs.first().map(|(i, _)| *i).unwrap_or(i64::MAX);
                        (first, pid, msgs)
                    })
                    .collect();
                orphans.sort_by_key(|(first, _, _)| *first);
                for (first_idx, pid, msgs) in orphans {
                    let recovered_msgs: Vec<Message> = msgs.into_iter().map(|(_, m)| m).collect();
                    let model = recovered_msgs
                        .iter()
                        .find_map(|m| m.model.as_deref())
                        .unwrap_or("")
                        .to_string();
                    tracing::warn!(
                        session_id,
                        orphan_prompt_id = %pid,
                        recovered_messages = recovered_msgs.len(),
                        "rescued orphaned session_messages rows without matching prompt row"
                    );
                    prompt_first_idx.push((
                        first_idx,
                        Prompt {
                            id: pid,
                            session_id: session_id.to_string(),
                            turn_index: next_turn_idx,
                            model,
                            status: "completed".to_string(),
                            token_usage: serde_json::json!({}),
                            started_at: None,
                            ended_at: None,
                            created_at: String::new(),
                            messages: recovered_msgs,
                        },
                    ));
                    next_turn_idx = next_turn_idx.saturating_add(1);
                }
                prompt_first_idx.sort_by_key(|(first_idx, p)| (*first_idx, p.turn_index));
            }

            for (_, prompt) in prompt_first_idx {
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
}
