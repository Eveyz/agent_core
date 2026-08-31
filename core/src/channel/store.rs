use anyhow::{Context, Result, bail};
use chrono::Utc;
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::json;
use std::path::{Path, PathBuf};

use crate::{agent_registry, memory::storage::Storage};

use super::{
    CHANNEL_RUN_MAX_HOPS, CHANNEL_RUN_MAX_MESSAGES, CHANNEL_RUN_MAX_TURNS, Channel,
    ChannelArtifact, ChannelEntry, ChannelEntryType, ChannelMembership, ChannelRun,
    ChannelRunStatus, CreateChannel, MembershipRole, SYSTEM_AUTHOR,
};

#[derive(Clone)]
pub struct ChannelStore {
    storage: Storage,
}

impl ChannelStore {
    pub fn new(storage: Storage) -> Self {
        Self { storage }
    }

    pub(crate) fn storage(&self) -> &Storage {
        &self.storage
    }

    pub fn get(&self, channel_id: &str) -> Result<Channel> {
        let db = self.storage.conn();
        load_channel(&db, channel_id)?.with_context(|| format!("channel '{channel_id}' not found"))
    }

    pub fn list(&self, project_id: &str) -> Result<Vec<Channel>> {
        let db = self.storage.conn();
        let mut statement = db.prepare(
            "SELECT id FROM agent_conversations
             WHERE project_id = ?1
             ORDER BY updated_at DESC, id DESC",
        )?;
        let ids = statement
            .query_map(params![project_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ids.into_iter()
            .map(|id| load_channel(&db, &id)?.with_context(|| format!("channel '{id}' not found")))
            .collect()
    }

    pub fn latest_direct(&self, agent_id: &str, project_id: &str) -> Result<Option<Channel>> {
        let db = self.storage.conn();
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
                 ORDER BY conversation.updated_at DESC, conversation.id DESC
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
        let tx = db.transaction()?;
        let channel = insert_channel_tx(&tx, &command, &lead)?;
        tx.commit()?;
        if let Err(error) = prepare_channel_workspace(&self.storage, &channel) {
            tracing::warn!("channel workspace setup failed: {error:#}");
        }
        Ok(channel)
    }

    pub fn add_member(&self, channel_id: &str, agent_id: &str) -> Result<Channel> {
        let agent = agent_registry::get(&self.storage, agent_id)
            .with_context(|| format!("channel member '{agent_id}' does not exist"))?;
        let mut db = self.storage.conn();
        let tx = db.transaction()?;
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
        let tx = db.transaction()?;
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
        let tx = db.transaction()?;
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
        let tx = db.transaction()?;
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
        let root = crate::paths::channel_workspace_dir(channel_id);
        list_artifacts_under(&root)
    }

    pub fn delete_artifact(&self, channel_id: &str, relative_path: &str) -> Result<()> {
        self.get(channel_id)?;
        let root = crate::paths::channel_workspace_dir(channel_id);
        let target = resolve_workspace_child(&root, relative_path)?;
        if target.is_dir() {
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
        let root = crate::paths::channel_workspace_dir(channel_id);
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
        list_artifacts_under(&root)
    }

    pub fn apply_back(&self, channel_id: &str) -> Result<String> {
        let channel = self.get(channel_id)?;
        let workspace = crate::paths::channel_workspace_dir(channel_id);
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
        let changed = workspace_changed_files(&workspace)?;
        if changed.is_empty() {
            return Ok("No workspace changes to apply.".into());
        }
        let mut copied = 0usize;
        for relative in &changed {
            let from = workspace.join(relative);
            let to = Path::new(&project_path).join(relative);
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if from.is_dir() {
                copy_dir_all(&from, &to)?;
            } else if from.exists() {
                std::fs::copy(&from, &to).with_context(|| {
                    format!("failed to apply '{}' to '{}'", from.display(), to.display())
                })?;
            }
            copied += 1;
        }
        Ok(format!(
            "Copied {copied} path(s) onto the project working tree. Resolve any conflicts there."
        ))
    }

    pub fn is_member(&self, channel_id: &str, agent_id: &str) -> Result<bool> {
        let db = self.storage.conn();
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
        let db = self.storage.conn();
        list_entries(&db, channel_id)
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
        let tx = db.transaction()?;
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
        let tx = db.transaction()?;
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
        let db = self.storage.conn();
        let Some(id) = active_run_id(&db, channel_id)? else {
            return Ok(None);
        };
        load_run(&db, &id)
    }

    pub fn run(&self, run_id: &str) -> Result<ChannelRun> {
        let db = self.storage.conn();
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

fn prepare_channel_workspace(storage: &Storage, channel: &Channel) -> Result<()> {
    let workspace = crate::paths::channel_workspace_dir(&channel.id);
    if let Some(parent) = workspace.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!("failed to create channel directory '{}'", parent.display())
        })?;
    }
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
    if !git_dir.exists() {
        std::fs::create_dir_all(&workspace)?;
        return Ok(());
    }
    if workspace.exists() {
        let empty = std::fs::read_dir(&workspace)?.next().is_none();
        if empty {
            let _ = std::fs::remove_dir(&workspace);
        }
    }
    let short_id = channel
        .id
        .get(..8.min(channel.id.len()))
        .unwrap_or(&channel.id);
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
    }
    Ok(())
}

pub(crate) fn insert_channel_tx(
    tx: &Transaction<'_>,
    command: &CreateChannel,
    lead: &agent_registry::AgentDef,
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
    let cwd = crate::paths::channel_workspace_dir(&id)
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
                    title, instructions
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

pub(crate) fn list_artifacts_under(root: &Path) -> Result<Vec<ChannelArtifact>> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut artifacts = Vec::new();
    let mut remaining = MAX_ARTIFACTS;
    collect_artifacts(root, root, &mut artifacts, &mut remaining)?;
    artifacts.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    Ok(artifacts)
}

fn collect_artifacts(
    root: &Path,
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
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let meta = entry.metadata()?;
        if meta.is_dir() {
            collect_artifacts(root, &path, out, remaining)?;
        } else {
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

fn copy_dir_all(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_all(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn workspace_changed_files(workspace: &Path) -> Result<Vec<PathBuf>> {
    let git_dir = workspace.join(".git");
    if git_dir.exists() || std::fs::symlink_metadata(workspace.join(".git")).is_ok() {
        let output = std::process::Command::new("git")
            .args(["status", "--porcelain", "-uall"])
            .current_dir(workspace)
            .output()
            .context("git status in channel workspace")?;
        if output.status.success() {
            let mut paths = Vec::new();
            for line in String::from_utf8_lossy(&output.stdout).lines() {
                let relative = line.get(3..).unwrap_or("").trim();
                if relative.is_empty() || relative == ".git" {
                    continue;
                }
                paths.push(PathBuf::from(relative));
            }
            if !paths.is_empty() {
                return Ok(paths);
            }
        }
        let diff = std::process::Command::new("git")
            .args(["diff", "--name-only", "HEAD"])
            .current_dir(workspace)
            .output()
            .context("git diff in channel workspace")?;
        if diff.status.success() {
            let paths = String::from_utf8_lossy(&diff.stdout)
                .lines()
                .filter(|line| !line.is_empty())
                .map(PathBuf::from)
                .collect::<Vec<_>>();
            if !paths.is_empty() {
                return Ok(paths);
            }
        }
    }
    Ok(list_artifacts_under(workspace)?
        .into_iter()
        .filter(|artifact| !artifact.is_dir)
        .map(|artifact| PathBuf::from(artifact.relative_path))
        .collect())
}

pub(crate) fn resolve_workspace_child(root: &Path, relative_path: &str) -> Result<PathBuf> {
    let relative = relative_path.trim();
    if relative.is_empty()
        || Path::new(relative).is_absolute()
        || relative.split(['/', '\\']).any(|part| part == "..")
    {
        bail!("invalid artifact path");
    }
    Ok(root.join(relative))
}
