use anyhow::{Context, Result, bail};
use chrono::Utc;
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::json;
use std::path::{Path, PathBuf};

pub(crate) use crate::workspace_isolation::resolve_workspace_child;
use crate::{
    agent_registry,
    memory::storage::Storage,
    workspace_isolation::{
        WorkspaceChange, apply_changes_to_project, cleanup_git_worktree, copy_dir_all,
        git_worktree_changed_files, has_git_entry,
    },
};

use super::{
    CHANNEL_RUN_MAX_HOPS, CHANNEL_RUN_MAX_MESSAGES, CHANNEL_RUN_MAX_TURNS, Channel,
    ChannelArtifact, ChannelEntry, ChannelEntryType, ChannelMembership, ChannelRun,
    ChannelRunStatus, CreateChannel, MembershipRole, SYSTEM_AUTHOR,
};

const BASE_COMMIT_FILE: &str = ".agverse-base-commit";
const IGNORED_ARTIFACT_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    ".venv",
    "__pycache__",
];

#[derive(Clone)]
pub struct ChannelStore {
    storage: Storage,
    channels_dir: Option<PathBuf>,
}

impl ChannelStore {
    pub fn new(storage: Storage) -> Self {
        Self {
            storage,
            channels_dir: None,
        }
    }

    pub fn with_channels_dir(storage: Storage, channels_dir: impl Into<PathBuf>) -> Self {
        Self {
            storage,
            channels_dir: Some(channels_dir.into()),
        }
    }

    pub(crate) fn storage(&self) -> &Storage {
        &self.storage
    }

    pub(crate) fn channel_dir(&self, channel_id: &str) -> PathBuf {
        self.channels_dir
            .as_ref()
            .map(|dir| dir.join(channel_id))
            .unwrap_or_else(|| crate::paths::channel_dir(channel_id))
    }

    pub(crate) fn channel_workspace_dir(&self, channel_id: &str) -> PathBuf {
        self.channel_dir(channel_id).join("workspace")
    }

    pub fn get(&self, channel_id: &str) -> Result<Channel> {
        let db = self.storage.read_conn();
        load_channel(&db, channel_id)?.with_context(|| format!("channel '{channel_id}' not found"))
    }

    pub fn list(&self, project_id: &str) -> Result<Vec<Channel>> {
        let db = self.storage.read_conn();
        let mut statement = db.prepare_cached(
            "SELECT ac.id FROM agent_conversations AS ac
             WHERE ac.project_id = ?1
             ORDER BY
               COALESCE(
                 (SELECT ce.created_at FROM channel_entries AS ce
                  WHERE ce.channel_id = ac.id
                  ORDER BY ce.sequence DESC
                  LIMIT 1),
                 ac.created_at
               ) DESC,
               ac.id DESC",
        )?;
        let ids = statement
            .query_map(params![project_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ids.into_iter()
            .map(|id| load_channel(&db, &id)?.with_context(|| format!("channel '{id}' not found")))
            .collect()
    }

    pub fn latest_direct(&self, agent_id: &str, project_id: &str) -> Result<Option<Channel>> {
        let db = self.storage.read_conn();
        let id: Option<String> = db
            .query_row(
                "SELECT conversation.id FROM agent_conversations AS conversation
                 JOIN channel_memberships AS membership
                   ON membership.channel_id = conversation.id
                 WHERE membership.agent_id = ?1
                   AND conversation.project_id = ?2
                   AND (
                     SELECT COUNT(*) FROM channel_memberships
                     WHERE channel_id = conversation.id
                   ) = 1
                 ORDER BY
                   COALESCE(
                     (SELECT ce.created_at FROM channel_entries AS ce
                      WHERE ce.channel_id = conversation.id
                      ORDER BY ce.sequence DESC
                      LIMIT 1),
                     conversation.created_at
                   ) DESC,
                   conversation.id DESC
                 LIMIT 1",
                params![agent_id, project_id],
                |row| row.get(0),
            )
            .optional()?;
        id.map(|id| load_channel(&db, &id)?.with_context(|| format!("channel '{id}' not found")))
            .transpose()
    }

    pub fn open_latest_direct(&self, agent_id: &str, project_id: Option<&str>) -> Result<Channel> {
        let project_id = project_id.unwrap_or("");
        if let Some(existing) = self.latest_direct(agent_id, project_id)? {
            return Ok(existing);
        }
        self.create_direct(agent_id, project_id)
    }

    pub fn create_direct(&self, agent_id: &str, project_id: &str) -> Result<Channel> {
        self.create(CreateChannel {
            title: String::new(),
            project_id: project_id.to_string(),
            agent_ids: vec![agent_id.to_string()],
            lead_agent_id: String::new(),
        })
    }

    pub fn create(&self, command: CreateChannel) -> Result<Channel> {
        if command.agent_ids.is_empty() {
            bail!("a channel needs at least one agent");
        }
        let mut seen = std::collections::HashSet::new();
        for agent_id in &command.agent_ids {
            if !seen.insert(agent_id) {
                bail!("duplicate agent '{agent_id}' in channel membership");
            }
            agent_registry::get(&self.storage, agent_id)
                .with_context(|| format!("channel member '{agent_id}' does not exist"))?;
        }
        let lead_id = if !command.lead_agent_id.trim().is_empty() {
            if !command
                .agent_ids
                .iter()
                .any(|id| id == &command.lead_agent_id)
            {
                bail!(
                    "lead '{}' is not in the channel membership list",
                    command.lead_agent_id
                );
            }
            command.lead_agent_id.clone()
        } else {
            command.agent_ids[0].clone()
        };
        let lead = agent_registry::get(&self.storage, &lead_id)?;
        let mut db = self.storage.conn();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let channel = insert_channel_tx(&tx, &command, &lead, self.channels_dir.as_deref())?;
        tx.commit()?;
        drop(db);
        let channel_dir = self.channel_dir(&channel.id);
        if let Err(error) = prepare_channel_workspace(&self.storage, &channel, &channel_dir) {
            tracing::warn!("channel workspace setup failed: {error:#}");
        }
        Ok(channel)
    }

    pub fn delete(&self, channel_id: &str) -> Result<()> {
        let channel = self.get(channel_id)?;
        let channel_dir = self.channel_dir(channel_id);
        let workspace = self.channel_workspace_dir(channel_id);

        let project_path: Option<String> = {
            let db = self.storage.conn();
            if channel.project_id.is_empty() || channel.project_id == "__adhoc_chat__" {
                None
            } else {
                db.query_row(
                    "SELECT path FROM projects WHERE id = ?1",
                    params![channel.project_id],
                    |row| row.get(0),
                )
                .optional()?
            }
        };

        cleanup_channel_git_worktree(
            &channel.id,
            project_path.as_deref(),
            &workspace,
            &channel_dir,
        );

        if channel_dir.exists() {
            std::fs::remove_dir_all(&channel_dir).with_context(|| {
                format!(
                    "failed to remove channel directory '{}'",
                    channel_dir.display()
                )
            })?;
        }

        let mut db = self.storage.conn();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM agent_swarm_messages
             WHERE message_id IN (
                 SELECT id FROM agent_messages
                 WHERE source_conversation_id = ?1 OR target_conversation_id = ?1
             )",
            params![channel_id],
        )?;
        tx.execute(
            "DELETE FROM agent_message_tasks
             WHERE recipient_conversation_id = ?1
                OR message_id IN (
                    SELECT id FROM agent_messages
                    WHERE source_conversation_id = ?1 OR target_conversation_id = ?1
                )
                OR output_message_id IN (
                    SELECT id FROM agent_messages
                    WHERE source_conversation_id = ?1 OR target_conversation_id = ?1
                )",
            params![channel_id],
        )?;
        tx.execute(
            "DELETE FROM agent_messages
             WHERE source_conversation_id = ?1 OR target_conversation_id = ?1",
            params![channel_id],
        )?;
        tx.execute(
            "DELETE FROM agent_conversations WHERE id = ?1",
            params![channel_id],
        )?;
        tx.execute(
            "DELETE FROM sessions WHERE id = ?1",
            params![channel.session_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn add_member(&self, channel_id: &str, agent_id: &str) -> Result<Channel> {
        let agent = agent_registry::get(&self.storage, agent_id)
            .with_context(|| format!("channel member '{agent_id}' does not exist"))?;
        let mut db = self.storage.conn();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let channel = load_channel(&tx, channel_id)?
            .with_context(|| format!("channel '{channel_id}' not found"))?;
        if channel.member(agent_id).is_some() {
            return Ok(channel);
        }
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "INSERT INTO channel_memberships (channel_id, agent_id, role, joined_at)
             VALUES (?1, ?2, 'member', ?3)",
            params![channel_id, agent_id, now],
        )?;
        append_entry_tx(
            &tx,
            channel_id,
            None,
            ChannelEntryType::MembershipEvent,
            SYSTEM_AUTHOR,
            json!({
                "text": format!("{} joined", agent.name),
                "agent_id": agent_id,
                "action": "joined",
            }),
        )?;
        touch_channel(&tx, channel_id, &now)?;
        tx.commit()?;
        load_channel(&db, channel_id)?.with_context(|| format!("channel '{channel_id}' not found"))
    }

    pub fn remove_member(&self, channel_id: &str, agent_id: &str) -> Result<Channel> {
        let agent = agent_registry::get(&self.storage, agent_id)
            .with_context(|| format!("channel member '{agent_id}' does not exist"))?;
        let mut db = self.storage.conn();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let channel = load_channel(&tx, channel_id)?
            .with_context(|| format!("channel '{channel_id}' not found"))?;
        if channel.member(agent_id).is_none() {
            return Ok(channel);
        }
        if channel.members.len() <= 1 {
            bail!("a channel needs at least one agent");
        }
        tx.execute(
            "DELETE FROM channel_memberships WHERE channel_id = ?1 AND agent_id = ?2",
            params![channel_id, agent_id],
        )?;
        let now = Utc::now().to_rfc3339();
        if channel.lead_agent_id == agent_id {
            let next_lead = channel
                .members
                .iter()
                .find(|member| member.agent_id != agent_id)
                .map(|member| member.agent_id.clone())
                .ok_or_else(|| anyhow::anyhow!("a channel needs at least one agent"))?;
            tx.execute(
                "UPDATE channel_memberships SET role = 'lead'
                 WHERE channel_id = ?1 AND agent_id = ?2",
                params![channel_id, next_lead],
            )?;
            tx.execute(
                "UPDATE agent_conversations SET agent_id = ?1, updated_at = ?2 WHERE id = ?3",
                params![next_lead, now, channel_id],
            )?;
        }
        append_entry_tx(
            &tx,
            channel_id,
            None,
            ChannelEntryType::MembershipEvent,
            SYSTEM_AUTHOR,
            json!({
                "text": format!("{} left", agent.name),
                "agent_id": agent_id,
                "action": "left",
            }),
        )?;
        touch_channel(&tx, channel_id, &now)?;
        tx.commit()?;
        load_channel(&db, channel_id)?.with_context(|| format!("channel '{channel_id}' not found"))
    }

    pub fn set_lead(&self, channel_id: &str, agent_id: &str) -> Result<Channel> {
        let agent = agent_registry::get(&self.storage, agent_id)
            .with_context(|| format!("channel member '{agent_id}' does not exist"))?;
        let mut db = self.storage.conn();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let channel = load_channel(&tx, channel_id)?
            .with_context(|| format!("channel '{channel_id}' not found"))?;
        if channel.member(agent_id).is_none() {
            bail!("agent '{agent_id}' is not a member of this channel");
        }
        if channel.lead_agent_id == agent_id {
            return Ok(channel);
        }
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "UPDATE channel_memberships SET role = 'member'
             WHERE channel_id = ?1 AND role = 'lead'",
            params![channel_id],
        )?;
        tx.execute(
            "UPDATE channel_memberships SET role = 'lead'
             WHERE channel_id = ?1 AND agent_id = ?2",
            params![channel_id, agent_id],
        )?;
        tx.execute(
            "UPDATE agent_conversations SET agent_id = ?1, updated_at = ?2 WHERE id = ?3",
            params![agent_id, now, channel_id],
        )?;
        append_entry_tx(
            &tx,
            channel_id,
            None,
            ChannelEntryType::MembershipEvent,
            SYSTEM_AUTHOR,
            json!({
                "text": format!("{} is now the default lead", agent.name),
                "agent_id": agent_id,
                "action": "lead",
            }),
        )?;
        touch_channel(&tx, channel_id, &now)?;
        tx.commit()?;
        load_channel(&db, channel_id)?.with_context(|| format!("channel '{channel_id}' not found"))
    }

    pub fn update(
        &self,
        channel_id: &str,
        title: Option<&str>,
        instructions: Option<&str>,
    ) -> Result<Channel> {
        let mut db = self.storage.conn();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let channel = load_channel(&tx, channel_id)?
            .with_context(|| format!("channel '{channel_id}' not found"))?;
        let now = Utc::now().to_rfc3339();
        let next_title = title
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(channel.title.as_str());
        let next_instructions = instructions.unwrap_or(channel.instructions.as_str());
        tx.execute(
            "UPDATE agent_conversations
             SET title = ?1, instructions = ?2, updated_at = ?3
             WHERE id = ?4",
            params![next_title, next_instructions, now, channel_id],
        )?;
        tx.execute(
            "UPDATE sessions SET title = ?1, updated_at = ?2 WHERE id = ?3",
            params![next_title, now, channel.session_id],
        )?;
        tx.commit()?;
        load_channel(&db, channel_id)?.with_context(|| format!("channel '{channel_id}' not found"))
    }

    pub fn list_artifacts(&self, channel_id: &str) -> Result<Vec<ChannelArtifact>> {
        self.get(channel_id)?;
        let channel_dir = self.channel_dir(channel_id);
        let root = self.channel_workspace_dir(channel_id);
        if !root.exists() {
            return Ok(Vec::new());
        }
        if is_git_worktree_workspace(&root) {
            let base_commit = read_base_commit(&channel_dir);
            return list_git_worktree_artifacts(&root, base_commit.as_deref());
        }
        list_artifacts_under(&root)
    }

    pub fn delete_artifact(&self, channel_id: &str, relative_path: &str) -> Result<()> {
        self.get(channel_id)?;
        let root = self.channel_workspace_dir(channel_id);
        let target = resolve_workspace_child(&root, relative_path)?;
        let meta = std::fs::symlink_metadata(&target).with_context(|| {
            format!("failed to inspect channel artifact '{}'", target.display())
        })?;
        if meta.file_type().is_symlink() {
            std::fs::remove_file(&target).with_context(|| {
                format!("failed to delete channel artifact '{}'", target.display())
            })?;
        } else if meta.file_type().is_dir() {
            std::fs::remove_dir_all(&target).with_context(|| {
                format!("failed to delete channel artifact '{}'", target.display())
            })?;
        } else {
            std::fs::remove_file(&target).with_context(|| {
                format!("failed to delete channel artifact '{}'", target.display())
            })?;
        }
        Ok(())
    }

    pub fn import_paths(
        &self,
        channel_id: &str,
        sources: &[PathBuf],
    ) -> Result<Vec<ChannelArtifact>> {
        self.get(channel_id)?;
        let root = self.channel_workspace_dir(channel_id);
        std::fs::create_dir_all(&root)
            .with_context(|| format!("failed to create channel workspace '{}'", root.display()))?;
        for source in sources {
            let name = source
                .file_name()
                .and_then(|name| name.to_str())
                .with_context(|| format!("invalid import path '{}'", source.display()))?;
            let target = resolve_workspace_child(&root, name)?;
            if source.is_dir() {
                copy_dir_all(source, &target)?;
            } else {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::copy(source, &target).with_context(|| {
                    format!(
                        "failed to import '{}' into '{}'",
                        source.display(),
                        target.display()
                    )
                })?;
            }
        }
        self.list_artifacts(channel_id)
    }

    pub fn apply_back(&self, channel_id: &str) -> Result<String> {
        let channel = self.get(channel_id)?;
        let channel_dir = self.channel_dir(channel_id);
        let workspace = self.channel_workspace_dir(channel_id);
        if !workspace.exists() {
            bail!("channel workspace is empty");
        }
        if channel.project_id.is_empty() || channel.project_id == "__adhoc_chat__" {
            bail!("adhoc channels have no project to apply back to; copy files from the workspace");
        }
        let db = self.storage.conn();
        let project_path: String = db
            .query_row(
                "SELECT path FROM projects WHERE id = ?1",
                params![channel.project_id],
                |row| row.get(0),
            )
            .with_context(|| format!("project '{}' not found", channel.project_id))?;
        drop(db);
        let base_commit = read_base_commit(&channel_dir);
        let changed = workspace_changed_files(&workspace, base_commit.as_deref())?;
        if changed.is_empty() {
            return Ok("No workspace changes to apply.".into());
        }
        let project_root = Path::new(&project_path);
        let report = apply_changes_to_project(&workspace, project_root, &changed)?;
        Ok(report.summary)
    }

    pub fn is_member(&self, channel_id: &str, agent_id: &str) -> Result<bool> {
        let db = self.storage.read_conn();
        Ok(db
            .query_row(
                "SELECT 1 FROM channel_memberships WHERE channel_id = ?1 AND agent_id = ?2",
                params![channel_id, agent_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    pub fn require_member(&self, channel_id: &str, agent_id: &str) -> Result<()> {
        if self.is_member(channel_id, agent_id)? {
            Ok(())
        } else {
            bail!("agent '{agent_id}' is not a member of this channel")
        }
    }

    pub fn entries(&self, channel_id: &str) -> Result<Vec<ChannelEntry>> {
        let db = self.storage.read_conn();
        list_entries(&db, channel_id)
    }

    pub fn entry_by_id(&self, entry_id: &str) -> Result<Option<ChannelEntry>> {
        let db = self.storage.read_conn();
        load_entry(&db, entry_id)
    }

    /// Load the latest `limit` entries via the `(channel_id, sequence)` index
    /// without scanning or deserializing older rows. Returns `(entries_asc, next_before_sequence)`.
    pub fn entries_window(
        &self,
        channel_id: &str,
        limit: usize,
    ) -> Result<(Vec<ChannelEntry>, Option<i64>)> {
        let db = self.storage.read_conn();
        let fetch = (limit.max(1) + 1) as i64;
        let mut statement = db.prepare_cached(
            "SELECT id, channel_id, run_id, entry_type, author, payload, sequence, created_at, updated_at
             FROM channel_entries
             WHERE channel_id = ?1
             ORDER BY sequence DESC
             LIMIT ?2",
        )?;
        let mut entries = statement
            .query_map(params![channel_id, fetch], entry_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let has_more = entries.len() > limit;
        if has_more {
            entries.truncate(limit);
        }
        entries.reverse();
        let next_before = if has_more {
            entries.first().map(|entry| entry.sequence)
        } else {
            None
        };
        Ok((entries, next_before))
    }

    /// Load only entries strictly newer than `after_sequence` using the index.
    pub fn entries_after(
        &self,
        channel_id: &str,
        after_sequence: i64,
    ) -> Result<Vec<ChannelEntry>> {
        let db = self.storage.read_conn();
        let mut statement = db.prepare_cached(
            "SELECT id, channel_id, run_id, entry_type, author, payload, sequence, created_at, updated_at
             FROM channel_entries
             WHERE channel_id = ?1 AND sequence > ?2
             ORDER BY sequence ASC",
        )?;
        let entries = statement
            .query_map(params![channel_id, after_sequence], entry_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(entries)
    }

    /// Fetch `(author, text, created_at)` of the latest entry via index seek + SQLite
    /// `json_extract`, avoiding deserializing historical entries or embedded tool transcripts.
    pub fn last_entry_summary(&self, channel_id: &str) -> Result<Option<(String, String, String)>> {
        let db = self.storage.read_conn();
        db.query_row(
            "SELECT author, COALESCE(json_extract(payload, '$.text'), ''), created_at
             FROM channel_entries
             WHERE channel_id = ?1
             ORDER BY sequence DESC
             LIMIT 1",
            params![channel_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
        .map_err(Into::into)
    }

    /// Fetch `(author, text)` of the latest entry via index seek + SQLite `json_extract`,
    /// avoiding deserializing historical entries or embedded tool transcripts.
    pub fn last_entry_preview(&self, channel_id: &str) -> Result<Option<(String, String)>> {
        Ok(self
            .last_entry_summary(channel_id)?
            .map(|(author, text, _)| (author, text)))
    }

    /// Count unread user-visible entries via an indexed SQL aggregate instead of
    /// loading all rows into memory.
    pub fn unread_count(&self, channel_id: &str, last_read_sequence: i64) -> Result<u32> {
        let db = self.storage.read_conn();
        let count: i64 = db.query_row(
            "SELECT COUNT(*) FROM channel_entries
             WHERE channel_id = ?1
               AND sequence > ?2
               AND (
                 entry_type IN ('agent_post', 'approval_request', 'input_request')
                 OR (
                   entry_type = 'run_status'
                   AND json_extract(payload, '$.status') IN ('failed', 'interrupted', 'completed_with_errors')
                 )
               )",
            params![channel_id, last_read_sequence],
            |row| row.get(0),
        )?;
        Ok(count.max(0) as u32)
    }

    /// Texts of `user_post` and `agent_post` entries starting from the latest `user_post`,
    /// extracted directly in SQLite without parsing embedded `messages` arrays.
    pub fn texts_since_last_user(&self, channel_id: &str) -> Result<Vec<String>> {
        let db = self.storage.read_conn();
        let start_seq: i64 = db.query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM channel_entries
                 WHERE channel_id = ?1 AND entry_type = 'user_post'",
            params![channel_id],
            |row| row.get(0),
        )?;
        let mut statement = db.prepare(
            "SELECT COALESCE(json_extract(payload, '$.text'), '')
             FROM channel_entries
             WHERE channel_id = ?1
               AND sequence >= ?2
               AND entry_type IN ('user_post', 'agent_post')
             ORDER BY sequence ASC",
        )?;
        let texts = statement
            .query_map(params![channel_id, start_seq], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|text| !text.trim().is_empty())
            .collect();
        Ok(texts)
    }

    /// Recent `(author, text)` dialogue turns for context-aware routing, extracted
    /// in SQLite without parsing full transcripts.
    pub fn recent_dialogue_snippets(
        &self,
        channel_id: &str,
        limit: usize,
    ) -> Result<Vec<(String, String)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let db = self.storage.read_conn();
        let mut statement = db.prepare_cached(
            "SELECT author, COALESCE(json_extract(payload, '$.text'), '')
             FROM channel_entries
             WHERE channel_id = ?1
               AND entry_type IN ('user_post', 'agent_post', 'delegation_card')
             ORDER BY sequence DESC
             LIMIT ?2",
        )?;
        let mut rows = statement
            .query_map(params![channel_id, limit as i64], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|(_, text)| !text.trim().is_empty())
            .collect::<Vec<_>>();
        rows.reverse();
        Ok(rows)
    }

    /// Load the channel's shared RoomBoard (Grok-Bots style shared working state).
    pub fn load_room_board(&self, channel_id: &str) -> Result<super::RoomBoard> {
        let db = self.storage.read_conn();
        let json: Option<String> = db
            .query_row(
                "SELECT room_board_json FROM agent_conversations WHERE id = ?1",
                params![channel_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(json
            .as_deref()
            .filter(|raw| !raw.trim().is_empty())
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default())
    }

    /// Persist the channel's shared RoomBoard.
    pub fn save_room_board(&self, channel_id: &str, board: &super::RoomBoard) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let json = serde_json::to_string(board)?;
        let db = self.storage.conn();
        db.execute(
            "UPDATE agent_conversations SET room_board_json = ?1, updated_at = ?2 WHERE id = ?3",
            params![json, now, channel_id],
        )?;
        Ok(())
    }

    /// Collaboration mode for this channel (`lead` or `roundtable`).
    pub fn collaboration_mode(&self, channel_id: &str) -> Result<String> {
        let db = self.storage.read_conn();
        let raw: Option<String> = db
            .query_row(
                "SELECT collaboration_mode FROM agent_conversations WHERE id = ?1",
                params![channel_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(match raw.as_deref().map(str::trim) {
            Some("roundtable") => "roundtable".to_string(),
            _ => "lead".to_string(),
        })
    }

    /// Update channel collaboration mode (`lead` | `roundtable`) without touching `updated_at`.
    pub fn set_collaboration_mode(&self, channel_id: &str, mode: &str) -> Result<String> {
        let normalized = match mode.trim().to_ascii_lowercase().as_str() {
            "roundtable" | "discussion" => "roundtable",
            "lead" | "lead_first" | "single_owner" | "" => "lead",
            other => bail!("unknown channel collaboration mode '{other}'"),
        };
        let db = self.storage.conn();
        let changed = db.execute(
            "UPDATE agent_conversations SET collaboration_mode = ?1 WHERE id = ?2",
            params![normalized, channel_id],
        )?;
        if changed == 0 {
            bail!("channel '{channel_id}' not found");
        }
        Ok(normalized.to_string())
    }

    /// Workspace binding mode for this channel (`isolated` scratch or `project` root).
    pub fn workspace_mode(&self, channel_id: &str) -> Result<super::ChannelWorkspaceMode> {
        let db = self.storage.read_conn();
        let raw: Option<String> = db
            .query_row(
                "SELECT workspace_mode FROM agent_conversations WHERE id = ?1",
                params![channel_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(super::ChannelWorkspaceMode::parse(
            raw.as_deref().unwrap_or("isolated"),
        ))
    }

    pub fn set_workspace_mode(
        &self,
        channel_id: &str,
        mode: super::ChannelWorkspaceMode,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let db = self.storage.conn();
        db.execute(
            "UPDATE agent_conversations SET workspace_mode = ?1, updated_at = ?2 WHERE id = ?3",
            params![mode.as_str(), now, channel_id],
        )?;
        Ok(())
    }

    /// Resolve the execution workspace directory for this channel.
    /// Defaults to `~/.agverse/channels/<id>/workspace`; when `workspace_mode`
    /// is `Project` and the linked project has an existing path on disk, binds
    /// directly to the project directory (protected by `WorkspaceLeaseManager`).
    pub fn resolved_workspace_dir(&self, channel_id: &str) -> Result<PathBuf> {
        let mode = self.workspace_mode(channel_id)?;
        if mode == super::ChannelWorkspaceMode::Project {
            let db = self.storage.read_conn();
            let project_path: Option<String> = db
                .query_row(
                    "SELECT p.path FROM agent_conversations AS c
                     JOIN projects AS p ON p.id = c.project_id
                     WHERE c.id = ?1",
                    params![channel_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(path) = project_path.filter(|p| !p.trim().is_empty()) {
                let candidate = PathBuf::from(path);
                if candidate.exists() {
                    return Ok(candidate);
                }
            }
        }
        Ok(self.channel_workspace_dir(channel_id))
    }

    pub fn append_entry(
        &self,
        channel_id: &str,
        run_id: Option<&str>,
        entry_type: ChannelEntryType,
        author: &str,
        payload: serde_json::Value,
    ) -> Result<ChannelEntry> {
        let mut db = self.storage.conn();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        load_channel(&tx, channel_id)?
            .with_context(|| format!("channel '{channel_id}' not found"))?;
        let entry = append_entry_tx(&tx, channel_id, run_id, entry_type, author, payload)?;
        touch_channel(&tx, channel_id, &entry.created_at)?;
        tx.commit()?;
        Ok(entry)
    }

    pub fn update_entry_payload(
        &self,
        entry_id: &str,
        payload: serde_json::Value,
    ) -> Result<ChannelEntry> {
        let now = Utc::now().to_rfc3339();
        let db = self.storage.conn();
        let changed = db.execute(
            "UPDATE channel_entries SET payload = ?1, updated_at = ?2 WHERE id = ?3",
            params![payload.to_string(), now, entry_id],
        )?;
        if changed == 0 {
            bail!("channel entry '{entry_id}' not found");
        }
        load_entry(&db, entry_id)?.with_context(|| format!("channel entry '{entry_id}' not found"))
    }

    pub fn start_run(
        &self,
        channel_id: &str,
        lead_agent_id: &str,
        goal: &str,
    ) -> Result<ChannelRun> {
        self.require_member(channel_id, lead_agent_id)?;
        let mut db = self.storage.conn();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if active_run_id(&tx, channel_id)?.is_some() {
            bail!("channel '{channel_id}' already has an open run");
        }
        let now = Utc::now().to_rfc3339();
        let run = ChannelRun {
            id: uuid::Uuid::new_v4().to_string(),
            channel_id: channel_id.to_string(),
            lead_agent_id: lead_agent_id.to_string(),
            status: ChannelRunStatus::Running,
            goal: goal.to_string(),
            max_messages: CHANNEL_RUN_MAX_MESSAGES,
            messages_used: 0,
            max_turns: CHANNEL_RUN_MAX_TURNS,
            turns_used: 0,
            max_hops: CHANNEL_RUN_MAX_HOPS,
            hops_used: 0,
            summary: String::new(),
            error: String::new(),
            workspace_id: String::new(),
            request_entry_id: String::new(),
            queue_position: 0,
            current_speaker: lead_agent_id.to_string(),
            speaker_plan_json: String::new(),
            lead_at_start: lead_agent_id.to_string(),
            participants_json: String::new(),
            outcome_json: String::new(),
            created_at: now.clone(),
            updated_at: now.clone(),
            completed_at: None,
        };
        tx.execute(
            "INSERT INTO channel_runs
             (id, channel_id, lead_agent_id, status, goal, max_messages, messages_used,
              max_turns, turns_used, max_hops, hops_used, summary, error, workspace_id,
              created_at, updated_at, completed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, 0, ?8, 0, '', '', '', ?9, ?9, NULL)",
            params![
                run.id,
                run.channel_id,
                run.lead_agent_id,
                run.status.as_str(),
                run.goal,
                run.max_messages,
                run.max_turns,
                run.max_hops,
                now
            ],
        )?;
        touch_channel(&tx, channel_id, &now)?;
        tx.commit()?;
        Ok(run)
    }

    pub fn active_run(&self, channel_id: &str) -> Result<Option<ChannelRun>> {
        let db = self.storage.read_conn();
        let Some(id) = active_run_id(&db, channel_id)? else {
            return Ok(None);
        };
        load_run(&db, &id)
    }

    pub fn run(&self, run_id: &str) -> Result<ChannelRun> {
        let db = self.storage.read_conn();
        load_run(&db, run_id)?.with_context(|| format!("channel run '{run_id}' not found"))
    }

    pub fn set_run_status(
        &self,
        run_id: &str,
        status: ChannelRunStatus,
        error: &str,
    ) -> Result<ChannelRun> {
        let now = Utc::now().to_rfc3339();
        let completed = if status.is_terminal() {
            Some(now.clone())
        } else {
            None
        };
        let db = self.storage.conn();
        let changed = db.execute(
            "UPDATE channel_runs
             SET status = ?1, error = ?2, updated_at = ?3, completed_at = ?4
             WHERE id = ?5",
            params![status.as_str(), error, now, completed, run_id],
        )?;
        if changed == 0 {
            bail!("channel run '{run_id}' not found");
        }
        load_run(&db, run_id)?.with_context(|| format!("channel run '{run_id}' not found"))
    }

    pub fn bind_workspace(&self, run_id: &str, workspace_id: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let db = self.storage.conn();
        let changed = db.execute(
            "UPDATE channel_runs SET workspace_id = ?1, updated_at = ?2 WHERE id = ?3",
            params![workspace_id, now, run_id],
        )?;
        if changed == 0 {
            bail!("channel run '{run_id}' not found");
        }
        Ok(())
    }
}

fn prepare_channel_workspace(
    storage: &Storage,
    channel: &Channel,
    channel_dir: &Path,
) -> Result<()> {
    let workspace = channel_dir.join("workspace");
    std::fs::create_dir_all(channel_dir).with_context(|| {
        format!(
            "failed to create channel directory '{}'",
            channel_dir.display()
        )
    })?;
    let adhoc = channel.project_id.is_empty() || channel.project_id == "__adhoc_chat__";
    if adhoc {
        std::fs::create_dir_all(&workspace).with_context(|| {
            format!(
                "failed to create channel workspace '{}'",
                workspace.display()
            )
        })?;
        return Ok(());
    }
    let db = storage.conn();
    let project_path: Option<String> = db
        .query_row(
            "SELECT path FROM projects WHERE id = ?1",
            params![channel.project_id],
            |row| row.get(0),
        )
        .optional()?;
    drop(db);
    let Some(project_path) = project_path else {
        std::fs::create_dir_all(&workspace)?;
        return Ok(());
    };
    let git_dir = std::path::Path::new(&project_path).join(".git");
    if !git_dir.exists() && std::fs::symlink_metadata(&git_dir).is_err() {
        std::fs::create_dir_all(&workspace)?;
        return Ok(());
    }
    if workspace.exists() {
        let empty = std::fs::read_dir(&workspace)?.next().is_none();
        if empty {
            let _ = std::fs::remove_dir(&workspace);
        }
    }
    let short_id = channel_short_id(&channel.id);
    let branch = format!("channel/{short_id}");
    let output = std::process::Command::new("git")
        .args([
            "worktree",
            "add",
            "-B",
            &branch,
            &workspace.to_string_lossy(),
            "HEAD",
        ])
        .current_dir(&project_path)
        .output()
        .with_context(|| format!("git worktree add for channel {}", channel.id))?;
    if !output.status.success() {
        tracing::warn!(
            "git worktree add failed for channel {}: {}",
            channel.id,
            String::from_utf8_lossy(&output.stderr)
        );
        std::fs::create_dir_all(&workspace)?;
        return Ok(());
    }
    let rev = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&workspace)
        .output()
        .with_context(|| format!("git rev-parse HEAD for channel {}", channel.id))?;
    if rev.status.success() {
        let base_commit = String::from_utf8_lossy(&rev.stdout).trim().to_string();
        if !base_commit.is_empty() {
            std::fs::write(
                channel_dir.join(BASE_COMMIT_FILE),
                format!("{base_commit}\n"),
            )
            .with_context(|| format!("failed to write base commit for channel {}", channel.id))?;
        }
    }
    Ok(())
}

fn channel_short_id(channel_id: &str) -> &str {
    channel_id
        .get(..8.min(channel_id.len()))
        .unwrap_or(channel_id)
}

fn read_base_commit(channel_dir: &Path) -> Option<String> {
    std::fs::read_to_string(channel_dir.join(BASE_COMMIT_FILE))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn cleanup_channel_git_worktree(
    channel_id: &str,
    project_path: Option<&str>,
    workspace: &Path,
    channel_dir: &Path,
) {
    if !has_git_entry(workspace) && !channel_dir.join(BASE_COMMIT_FILE).exists() {
        return;
    }
    let branch = format!("channel/{}", channel_short_id(channel_id));
    cleanup_git_worktree(
        project_path,
        workspace,
        channel_dir,
        Some(&branch),
        channel_id,
    );
}

pub(crate) fn insert_channel_tx(
    tx: &Transaction<'_>,
    command: &CreateChannel,
    lead: &agent_registry::AgentDef,
    channels_dir: Option<&Path>,
) -> Result<Channel> {
    let id = uuid::Uuid::new_v4().to_string();
    let session_id = uuid::Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    let project_id = command.project_id.as_str();
    if !project_id.is_empty() && project_id != "__adhoc_chat__" {
        tx.query_row(
            "SELECT 1 FROM projects WHERE id = ?1",
            params![project_id],
            |_| Ok(()),
        )
        .optional()?
        .with_context(|| format!("project '{project_id}' not found"))?;
    }
    let cwd = channels_dir
        .map(|dir| dir.join(&id).join("workspace"))
        .unwrap_or_else(|| crate::paths::channel_workspace_dir(&id))
        .to_string_lossy()
        .into_owned();
    let title = if command.title.trim().is_empty() {
        lead.name.clone()
    } else {
        command.title.trim().to_string()
    };
    tx.execute(
        "INSERT INTO sessions
         (id, title, start_time, message_count, prompt_count, cwd, model_used,
          parent_session_id, session_type, project_id, mode, created_at, updated_at)
         VALUES (?1, ?2, ?3, 0, 0, ?4, ?5, '', 'agent', ?6, 'build', ?3, ?3)",
        params![session_id, title, now, cwd, lead.model, project_id],
    )?;
    tx.execute(
        "INSERT INTO agent_conversations
         (id, agent_id, project_id, session_id, title, instructions, unread_count,
          last_read_sequence, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, '', 0, 0, ?6, ?6)",
        params![id, lead.id, project_id, session_id, title, now],
    )?;
    for (index, agent_id) in ordered_agent_ids(command, &lead.id).into_iter().enumerate() {
        let role = if index == 0 {
            MembershipRole::Lead
        } else {
            MembershipRole::Member
        };
        tx.execute(
            "INSERT INTO channel_memberships (channel_id, agent_id, role, joined_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![id, agent_id, role.as_str(), now],
        )?;
    }
    load_channel(tx, &id)?.with_context(|| format!("channel '{id}' not found after insert"))
}

pub(crate) fn load_channel(db: &rusqlite::Connection, channel_id: &str) -> Result<Option<Channel>> {
    let row = db
        .query_row(
            "SELECT id, agent_id, project_id, session_id, unread_count, created_at, updated_at,
                    title, instructions, COALESCE(NULLIF(collaboration_mode, ''), 'lead')
             FROM agent_conversations WHERE id = ?1",
            params![channel_id],
            |row| {
                Ok(Channel {
                    id: row.get(0)?,
                    lead_agent_id: row.get(1)?,
                    project_id: row.get(2)?,
                    session_id: row.get(3)?,
                    unread_count: row.get::<_, i64>(4)? as u32,
                    created_at: row.get(5)?,
                    updated_at: row.get(6)?,
                    title: row.get(7)?,
                    instructions: row.get(8)?,
                    collaboration_mode: row.get(9)?,
                    members: Vec::new(),
                })
            },
        )
        .optional()?;
    let Some(mut channel) = row else {
        return Ok(None);
    };
    channel.members = list_members(db, &channel.id)?;
    Ok(Some(channel))
}

fn list_members(db: &rusqlite::Connection, channel_id: &str) -> Result<Vec<ChannelMembership>> {
    let mut statement = db.prepare(
        "SELECT channel_id, agent_id, role, joined_at
         FROM channel_memberships WHERE channel_id = ?1
         ORDER BY joined_at ASC, agent_id ASC",
    )?;
    let members = statement
        .query_map(params![channel_id], |row| {
            let role: String = row.get(2)?;
            Ok(ChannelMembership {
                channel_id: row.get(0)?,
                agent_id: row.get(1)?,
                role: MembershipRole::parse(&role).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        2,
                        rusqlite::types::Type::Text,
                        error.into(),
                    )
                })?,
                joined_at: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(members)
}

fn list_entries(db: &rusqlite::Connection, channel_id: &str) -> Result<Vec<ChannelEntry>> {
    let mut statement = db.prepare(
        "SELECT id, channel_id, run_id, entry_type, author, payload, sequence, created_at, updated_at
         FROM channel_entries WHERE channel_id = ?1 ORDER BY sequence ASC",
    )?;
    let entries = statement
        .query_map(params![channel_id], entry_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(entries)
}

fn load_entry(db: &rusqlite::Connection, entry_id: &str) -> Result<Option<ChannelEntry>> {
    db.query_row(
        "SELECT id, channel_id, run_id, entry_type, author, payload, sequence, created_at, updated_at
         FROM channel_entries WHERE id = ?1",
        params![entry_id],
        entry_from_row,
    )
    .optional()
    .map_err(Into::into)
}

fn entry_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ChannelEntry> {
    let entry_type: String = row.get(3)?;
    let payload: String = row.get(5)?;
    Ok(ChannelEntry {
        id: row.get(0)?,
        channel_id: row.get(1)?,
        run_id: row.get(2)?,
        entry_type: ChannelEntryType::parse(&entry_type).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, error.into())
        })?,
        author: row.get(4)?,
        payload: serde_json::from_str(&payload).unwrap_or(json!({})),
        sequence: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

pub(crate) fn append_entry_tx(
    tx: &Transaction<'_>,
    channel_id: &str,
    run_id: Option<&str>,
    entry_type: ChannelEntryType,
    author: &str,
    payload: serde_json::Value,
) -> Result<ChannelEntry> {
    let now = Utc::now().to_rfc3339();
    let next: i64 = tx.query_row(
        "UPDATE agent_conversations
         SET next_entry_sequence = next_entry_sequence + 1
         WHERE id = ?1
         RETURNING next_entry_sequence",
        params![channel_id],
        |row| row.get(0),
    )?;
    let entry = ChannelEntry {
        id: uuid::Uuid::new_v4().to_string(),
        channel_id: channel_id.to_string(),
        run_id: run_id.map(str::to_string),
        entry_type,
        author: author.to_string(),
        payload,
        sequence: next,
        created_at: now.clone(),
        updated_at: now.clone(),
    };
    tx.execute(
        "INSERT INTO channel_entries
         (id, channel_id, run_id, entry_type, author, payload, sequence, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
        params![
            entry.id,
            entry.channel_id,
            entry.run_id,
            entry.entry_type.as_str(),
            entry.author,
            entry.payload.to_string(),
            entry.sequence,
            now
        ],
    )?;
    Ok(entry)
}

pub(crate) fn touch_channel(tx: &Transaction<'_>, channel_id: &str, now: &str) -> Result<()> {
    tx.execute(
        "UPDATE agent_conversations SET updated_at = ?1 WHERE id = ?2",
        params![now, channel_id],
    )?;
    Ok(())
}

pub(crate) const EXECUTING_STATUSES: &str = "'running', 'waiting_agent', 'waiting_workspace', \
     'waiting_approval', 'waiting_input', 'completing', 'cancelling'";

fn ordered_agent_ids(command: &CreateChannel, lead_id: &str) -> Vec<String> {
    let mut ids = vec![lead_id.to_string()];
    for agent_id in &command.agent_ids {
        if agent_id != lead_id {
            ids.push(agent_id.clone());
        }
    }
    ids
}

fn active_run_id(db: &rusqlite::Connection, channel_id: &str) -> Result<Option<String>> {
    db.query_row(
        &format!(
            "SELECT id FROM channel_runs
             WHERE channel_id = ?1
               AND status IN ({EXECUTING_STATUSES})
             ORDER BY created_at ASC, id ASC LIMIT 1"
        ),
        params![channel_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

fn load_run(db: &rusqlite::Connection, run_id: &str) -> Result<Option<ChannelRun>> {
    db.query_row(
        "SELECT id, channel_id, lead_agent_id, status, goal, max_messages, messages_used,
                max_turns, turns_used, max_hops, hops_used, summary, error, workspace_id,
                created_at, updated_at, completed_at,
                COALESCE(request_entry_id, ''), COALESCE(queue_position, 0),
                COALESCE(current_speaker, ''), COALESCE(speaker_plan_json, ''),
                COALESCE(lead_at_start, lead_agent_id), COALESCE(participants_json, ''),
                COALESCE(outcome_json, '')
         FROM channel_runs WHERE id = ?1",
        params![run_id],
        |row| {
            let status: String = row.get(3)?;
            Ok(ChannelRun {
                id: row.get(0)?,
                channel_id: row.get(1)?,
                lead_agent_id: row.get(2)?,
                status: ChannelRunStatus::parse(&status).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        3,
                        rusqlite::types::Type::Text,
                        error.into(),
                    )
                })?,
                goal: row.get(4)?,
                max_messages: row.get::<_, i64>(5)? as u32,
                messages_used: row.get::<_, i64>(6)? as u32,
                max_turns: row.get::<_, i64>(7)? as u32,
                turns_used: row.get::<_, i64>(8)? as u32,
                max_hops: row.get::<_, i64>(9)? as u8,
                hops_used: row.get::<_, i64>(10)? as u8,
                summary: row.get(11)?,
                error: row.get(12)?,
                workspace_id: row.get(13)?,
                created_at: row.get(14)?,
                updated_at: row.get(15)?,
                completed_at: row.get(16)?,
                request_entry_id: row.get(17)?,
                queue_position: row.get(18)?,
                current_speaker: row.get(19)?,
                speaker_plan_json: row.get(20)?,
                lead_at_start: row.get(21)?,
                participants_json: row.get(22)?,
                outcome_json: row.get(23)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

const MAX_ARTIFACTS: usize = 200;

fn is_git_worktree_workspace(workspace: &Path) -> bool {
    has_git_entry(workspace)
}

pub(crate) fn list_artifacts_under(root: &Path) -> Result<Vec<ChannelArtifact>> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    let canonical_root = std::fs::canonicalize(root).ok();
    let mut artifacts = Vec::new();
    let mut remaining = MAX_ARTIFACTS;
    collect_artifacts(
        root,
        canonical_root.as_deref(),
        root,
        &mut artifacts,
        &mut remaining,
    )?;
    artifacts.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    Ok(artifacts)
}

fn collect_artifacts(
    root: &Path,
    canonical_root: Option<&Path>,
    dir: &Path,
    out: &mut Vec<ChannelArtifact>,
    remaining: &mut usize,
) -> Result<()> {
    if *remaining == 0 {
        return Ok(());
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| {
                format!("failed to list channel artifacts in '{}'", dir.display())
            });
        }
    };
    for entry in entries {
        if *remaining == 0 {
            break;
        }
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if meta.file_type().is_symlink() {
            let Some(canon_root) = canonical_root else {
                continue;
            };
            let Ok(resolved) = std::fs::canonicalize(&path) else {
                continue;
            };
            if !resolved.starts_with(canon_root) {
                continue;
            }
            if resolved.is_dir() {
                continue;
            }
        }
        if meta.file_type().is_dir() {
            if IGNORED_ARTIFACT_DIRS
                .iter()
                .any(|ignored| *ignored == name.as_ref())
            {
                continue;
            }
            collect_artifacts(root, canonical_root, &path, out, remaining)?;
        } else {
            let relative = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push(ChannelArtifact {
                relative_path: relative,
                size: meta.len(),
                is_dir: false,
            });
            *remaining = remaining.saturating_sub(1);
        }
    }
    Ok(())
}

fn list_git_worktree_artifacts(
    workspace: &Path,
    base_commit: Option<&str>,
) -> Result<Vec<ChannelArtifact>> {
    let changes = workspace_changed_files(workspace, base_commit)?;
    let mut artifacts = Vec::new();
    for change in changes {
        if artifacts.len() >= MAX_ARTIFACTS {
            break;
        }
        let WorkspaceChange::Upsert(relative) = change else {
            continue;
        };
        let rel_str = relative.to_string_lossy().replace('\\', "/");
        let path = workspace.join(&relative);
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        artifacts.push(ChannelArtifact {
            relative_path: rel_str,
            size: meta.len(),
            is_dir: meta.file_type().is_dir(),
        });
    }
    artifacts.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    Ok(artifacts)
}

fn workspace_changed_files(
    workspace: &Path,
    base_commit: Option<&str>,
) -> Result<Vec<WorkspaceChange>> {
    if is_git_worktree_workspace(workspace) {
        return git_worktree_changed_files(workspace, base_commit);
    }

    Ok(list_artifacts_under(workspace)?
        .into_iter()
        .filter(|artifact| !artifact.is_dir)
        .map(|artifact| WorkspaceChange::Upsert(PathBuf::from(artifact.relative_path)))
        .collect())
}
