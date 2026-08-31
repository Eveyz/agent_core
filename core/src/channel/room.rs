//! The only Channel seam callers (Tauri, tests) should use.
//!
//! Store, swarm, sessions, and workspace stay behind this module.

use anyhow::{Context, Result, bail};
use chrono::Utc;
use parking_lot::Mutex;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use crate::memory::storage::Storage;
use crate::types::Message;

use super::coordinate::MemberProfile;
use super::projection::{ProjectedTurnInput, causal_entries, project};
use super::speakers::speaker_plan_classified;
use super::store::{
    ChannelStore, EXECUTING_STATUSES, append_entry_tx, load_channel, touch_channel,
};
use super::{
    Channel, ChannelEntry, ChannelEntryType, ChannelMembership, ChannelRun, ChannelRunStatus,
    CreateChannel, IntentClassifier, MembershipRole, SYSTEM_AUTHOR, USER_AUTHOR,
};

pub trait Clock: Send + Sync {
    fn now_rfc3339(&self) -> String;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now_rfc3339(&self) -> String {
        Utc::now().to_rfc3339()
    }
}

pub trait RoomExecutor: Send + Sync {
    fn schedule(&self, room: ChannelRoom, run_id: String);
}

#[derive(Default)]
pub struct FakeExecutor {
    scheduled: Mutex<Vec<String>>,
}

impl FakeExecutor {
    pub fn scheduled(&self) -> Vec<String> {
        self.scheduled.lock().clone()
    }
}

impl RoomExecutor for FakeExecutor {
    fn schedule(&self, _room: ChannelRoom, run_id: String) {
        self.scheduled.lock().push(run_id);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChannelCommand {
    CreateChannel {
        title: String,
        agent_ids: Vec<String>,
        lead_agent_id: String,
        project_id: Option<String>,
        idempotency_key: String,
    },
    EnsureDirect {
        agent_id: String,
        project_id: String,
        idempotency_key: String,
    },
    PostMessage {
        channel_id: String,
        text: String,
        mentions: Vec<String>,
        idempotency_key: String,
        ask_everyone: Option<bool>,
    },
    StopRun {
        channel_id: String,
        run_id: Option<String>,
    },
    RetryTurn {
        channel_id: String,
        run_id: String,
        turn_id: String,
    },
    ResolveApproval {
        channel_id: String,
        run_id: String,
        approved: bool,
    },
    ProvideInput {
        channel_id: String,
        run_id: String,
        text: String,
    },
    AddMember {
        channel_id: String,
        agent_id: String,
    },
    RemoveMember {
        channel_id: String,
        agent_id: String,
    },
    ChangeLead {
        channel_id: String,
        agent_id: String,
    },
    UpdateSettings {
        channel_id: String,
        title: Option<String>,
        instructions: Option<String>,
    },
    MarkRead {
        channel_id: String,
        sequence: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CommandOutcome {
    ChannelCreated {
        channel_id: String,
    },
    DirectOpened {
        channel_id: String,
        created: bool,
    },
    PostAccepted {
        entry_id: String,
        run_id: String,
        queue_position: i64,
    },
    RunStopped {
        run_id: String,
        status: ChannelRunStatus,
    },
    TurnRetryAccepted {
        run_id: String,
        turn_id: String,
    },
    ApprovalResolved {
        run_id: String,
    },
    InputProvided {
        run_id: String,
    },
    SettingsUpdated {
        channel_revision: String,
    },
    MemberChanged {
        channel_revision: String,
    },
    ReadUpdated {
        last_read_sequence: i64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentTurnKind {
    Required,
    Optional,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentTurnStatus {
    Queued,
    Running,
    Passed,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl AgentTurnStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Passed => "passed",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "passed" => Ok(Self::Passed),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            "interrupted" => Ok(Self::Interrupted),
            other => bail!("unknown agent turn status '{other}'"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTurnLedger {
    pub id: String,
    pub run_id: String,
    pub agent_id: String,
    pub ordinal: i64,
    pub kind: AgentTurnKind,
    pub status: AgentTurnStatus,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub agent_post_id: Option<String>,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RunOutcome {
    pub successful_post_ids: Vec<String>,
    pub failed_agents: Vec<String>,
    pub passed_agents: Vec<String>,
    pub cancelled_agents: Vec<String>,
    pub final_post_id: Option<String>,
}

impl RunOutcome {
    pub fn summary_text(&self) -> String {
        if self.successful_post_ids.is_empty()
            && self.failed_agents.is_empty()
            && self.passed_agents.is_empty()
        {
            return "The room stayed quiet.".to_string();
        }
        let mut parts = Vec::new();
        if !self.successful_post_ids.is_empty() {
            parts.push(format!("{} replies", self.successful_post_ids.len()));
        }
        if !self.passed_agents.is_empty() {
            parts.push(format!("{} passed", self.passed_agents.len()));
        }
        if !self.failed_agents.is_empty() {
            parts.push(format!("{} failed", self.failed_agents.len()));
        }
        if !self.cancelled_agents.is_empty() {
            parts.push(format!("{} cancelled", self.cancelled_agents.len()));
        }
        parts.join(", ")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunView {
    pub run: ChannelRun,
    pub turns: Vec<AgentTurnLedger>,
    pub outcome: Option<RunOutcome>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueuedRunView {
    pub run_id: String,
    pub request_entry_id: String,
    pub queue_position: i64,
    pub enqueued_at: String,
    pub speaker_plan_snapshot: super::SpeakerPlan,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LiveTurn {
    pub turn_id: String,
    pub agent_id: String,
    pub overlay_revision: u64,
    pub blocks: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingAction {
    pub kind: String,
    pub run_id: String,
    pub turn_id: Option<String>,
    pub prompt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadState {
    pub last_read_sequence: i64,
    pub unread_count: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomSnapshot {
    pub channel: Channel,
    pub entries: Vec<ChannelEntry>,
    pub next_before_sequence: Option<i64>,
    pub active_run: Option<RunView>,
    pub queued_runs: Vec<QueuedRunView>,
    pub live_turns: Vec<LiveTurn>,
    pub pending_actions: Vec<PendingAction>,
    pub read_state: ReadState,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObserveCursor {
    pub entry_sequence: i64,
    pub overlay_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomDelta {
    pub entries: Vec<ChannelEntry>,
    pub live_turns: Vec<LiveTurn>,
    pub cursor: ObserveCursor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListScope {
    pub project_id: String,
    pub after_updated_at: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelListItem {
    pub channel_id: String,
    pub title: String,
    pub is_direct: bool,
    pub lead_agent_id: String,
    pub member_previews: Vec<String>,
    pub last_entry_preview: String,
    pub last_author: String,
    pub last_activity_at: String,
    pub unread_count: u32,
    pub run_state: String,
    pub queue_depth: u32,
    pub needs_user_action: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelListPage {
    pub items: Vec<ChannelListItem>,
}

struct LiveState {
    revision: u64,
    turns: Vec<LiveTurn>,
}

#[derive(Clone)]
pub struct ChannelRoom {
    store: ChannelStore,
    storage: Storage,
    executor: Arc<dyn RoomExecutor>,
    clock: Arc<dyn Clock>,
    live: Arc<Mutex<HashMap<String, LiveState>>>,
    cancellations: Arc<Mutex<HashMap<String, CancellationToken>>>,
    classifier: Option<Arc<dyn IntentClassifier>>,
}

impl ChannelRoom {
    pub fn new(storage: Storage, executor: Arc<dyn RoomExecutor>) -> Self {
        Self::with_clock(storage, executor, Arc::new(SystemClock))
    }

    pub fn with_clock(
        storage: Storage,
        executor: Arc<dyn RoomExecutor>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            store: ChannelStore::new(storage.clone()),
            storage,
            executor,
            clock,
            live: Arc::new(Mutex::new(HashMap::new())),
            cancellations: Arc::new(Mutex::new(HashMap::new())),
            classifier: None,
        }
    }

    pub fn with_intent_classifier(mut self, classifier: Arc<dyn IntentClassifier>) -> Self {
        self.classifier = Some(classifier);
        self
    }

    pub fn run_cancel_token(&self, run_id: &str) -> CancellationToken {
        self.cancellations
            .lock()
            .entry(run_id.to_string())
            .or_insert_with(CancellationToken::new)
            .clone()
    }

    fn cancel_run_token(&self, run_id: &str) {
        self.cancellations
            .lock()
            .entry(run_id.to_string())
            .or_insert_with(CancellationToken::new)
            .cancel();
    }

    fn schedule_run(&self, run_id: String) {
        self.cancellations
            .lock()
            .insert(run_id.clone(), CancellationToken::new());
        self.executor.schedule(self.clone(), run_id);
    }

    pub fn store(&self) -> &ChannelStore {
        &self.store
    }

    pub fn channel(&self, channel_id: &str) -> Result<Channel> {
        self.store.get(channel_id)
    }

    pub fn list_artifacts(&self, channel_id: &str) -> Result<Vec<super::ChannelArtifact>> {
        self.store.list_artifacts(channel_id)
    }

    pub fn delete_artifact(&self, channel_id: &str, relative_path: &str) -> Result<()> {
        self.store.delete_artifact(channel_id, relative_path)
    }

    pub fn import_paths(
        &self,
        channel_id: &str,
        sources: &[std::path::PathBuf],
    ) -> Result<Vec<super::ChannelArtifact>> {
        self.store.import_paths(channel_id, sources)
    }

    pub fn apply_back(&self, channel_id: &str) -> Result<String> {
        self.store.apply_back(channel_id)
    }

    pub fn command(&self, command: ChannelCommand) -> Result<CommandOutcome> {
        match command {
            ChannelCommand::CreateChannel {
                title,
                agent_ids,
                lead_agent_id,
                project_id,
                idempotency_key,
            } => self.create_channel(title, agent_ids, lead_agent_id, project_id, idempotency_key),
            ChannelCommand::EnsureDirect {
                agent_id,
                project_id,
                idempotency_key,
            } => self.ensure_direct(agent_id, project_id, idempotency_key),
            ChannelCommand::PostMessage {
                channel_id,
                text,
                mentions,
                idempotency_key,
                ask_everyone,
            } => self.post_message(channel_id, text, mentions, idempotency_key, ask_everyone),
            ChannelCommand::StopRun { channel_id, run_id } => self.stop_run(&channel_id, run_id),
            ChannelCommand::RetryTurn {
                channel_id,
                run_id,
                turn_id,
            } => self.retry_turn(&channel_id, &run_id, &turn_id),
            ChannelCommand::ResolveApproval {
                channel_id, run_id, ..
            } => self.resolve_approval(&channel_id, &run_id),
            ChannelCommand::ProvideInput {
                channel_id, run_id, ..
            } => self.provide_input(&channel_id, &run_id),
            ChannelCommand::AddMember {
                channel_id,
                agent_id,
            } => {
                let channel = self.store.add_member(&channel_id, &agent_id)?;
                Ok(CommandOutcome::MemberChanged {
                    channel_revision: channel.updated_at,
                })
            }
            ChannelCommand::RemoveMember {
                channel_id,
                agent_id,
            } => {
                let channel = self.store.remove_member(&channel_id, &agent_id)?;
                Ok(CommandOutcome::MemberChanged {
                    channel_revision: channel.updated_at,
                })
            }
            ChannelCommand::ChangeLead {
                channel_id,
                agent_id,
            } => {
                let channel = self.store.set_lead(&channel_id, &agent_id)?;
                Ok(CommandOutcome::MemberChanged {
                    channel_revision: channel.updated_at,
                })
            }
            ChannelCommand::UpdateSettings {
                channel_id,
                title,
                instructions,
            } => {
                let channel =
                    self.store
                        .update(&channel_id, title.as_deref(), instructions.as_deref())?;
                Ok(CommandOutcome::SettingsUpdated {
                    channel_revision: channel.updated_at,
                })
            }
            ChannelCommand::MarkRead {
                channel_id,
                sequence,
            } => self.mark_read(&channel_id, sequence),
        }
    }

    pub fn snapshot(&self, channel_id: &str) -> Result<RoomSnapshot> {
        self.snapshot_window(channel_id, 80)
    }

    pub fn snapshot_window(&self, channel_id: &str, limit: usize) -> Result<RoomSnapshot> {
        let channel = self.store.get(channel_id)?;
        let all = self.store.entries(channel_id)?;
        let next_before_sequence = if all.len() > limit {
            Some(all[all.len() - limit].sequence)
        } else {
            None
        };
        let last_read = last_read_sequence(&self.storage, channel_id)?;
        let unread_count = unread_from(&all, last_read);
        let entries = if all.len() > limit {
            all[all.len() - limit..].to_vec()
        } else {
            all
        };
        let active = self
            .store
            .active_run(channel_id)?
            .map(|run| self.run_view(&run))
            .transpose()?;
        let queued_runs = self.queued_runs(channel_id)?;
        let live_turns = self
            .live
            .lock()
            .get(channel_id)
            .map(|state| state.turns.clone())
            .unwrap_or_default();
        let pending_actions = pending_from(&active, &channel);
        let mut channel = channel;
        channel.title = super::resolved_title(&channel, &self.storage);
        channel.unread_count = unread_count;
        Ok(RoomSnapshot {
            channel,
            entries,
            next_before_sequence,
            active_run: active,
            queued_runs,
            live_turns,
            pending_actions,
            read_state: ReadState {
                last_read_sequence: last_read,
                unread_count,
            },
        })
    }

    pub fn observe(&self, channel_id: &str, cursor: ObserveCursor) -> Result<RoomDelta> {
        let entries = self
            .store
            .entries(channel_id)?
            .into_iter()
            .filter(|entry| entry.sequence > cursor.entry_sequence)
            .collect::<Vec<_>>();
        let live = self.live.lock();
        let state = live.get(channel_id);
        let overlay_revision = state.map(|s| s.revision).unwrap_or(0);
        let live_turns = if overlay_revision > cursor.overlay_revision {
            state.map(|s| s.turns.clone()).unwrap_or_default()
        } else {
            Vec::new()
        };
        let entry_sequence = entries
            .last()
            .map(|entry| entry.sequence)
            .unwrap_or(cursor.entry_sequence);
        Ok(RoomDelta {
            entries,
            live_turns,
            cursor: ObserveCursor {
                entry_sequence,
                overlay_revision,
            },
        })
    }

    pub fn list(&self, scope: ListScope) -> Result<ChannelListPage> {
        let channels = self.store.list(&scope.project_id)?;
        let limit = scope.limit.unwrap_or(50);
        let mut items = Vec::new();
        for channel in channels.into_iter().take(limit) {
            if let Some(after) = &scope.after_updated_at
                && channel.updated_at <= *after
            {
                continue;
            }
            items.push(self.list_item(&channel)?);
        }
        Ok(ChannelListPage { items })
    }

    pub fn project_run(&self, run_id: &str, agent_id: &str) -> Result<ProjectedTurnInput> {
        let run = self.store.run(run_id)?;
        let channel = self.store.get(&run.channel_id)?;
        let request = self
            .store
            .entries(&run.channel_id)?
            .into_iter()
            .find(|entry| entry.id == run.request_entry_id)
            .with_context(|| format!("request entry '{}' missing", run.request_entry_id))?;
        let completed_prior = completed_prior_run_ids(&self.storage, &run)?;
        let all = self.store.entries(&run.channel_id)?;
        let timeline = causal_entries(&all, &request, &run.id, &completed_prior);
        let workspace = crate::paths::channel_workspace_dir(&channel.id)
            .to_string_lossy()
            .into_owned();
        let mut channel = channel;
        channel.title = super::resolved_title(&channel, &self.storage);
        Ok(project(
            &channel,
            &run,
            agent_id,
            &timeline,
            &request.text(),
            None,
            Vec::new(),
            &workspace,
            "rw",
        )
        .to_projected_input())
    }

    pub fn turns(&self, run_id: &str) -> Result<Vec<AgentTurnLedger>> {
        load_turns(&self.storage, run_id)
    }

    fn record_speaker_post(
        &self,
        run_id: &str,
        channel_id: &str,
        agent_id: &str,
        text: &str,
        outcome: &str,
        success: bool,
        messages: &[Message],
    ) -> Result<()> {
        let now = self.clock.now_rfc3339();
        let artifacts: Vec<String> = self
            .store
            .list_artifacts(channel_id)
            .unwrap_or_default()
            .into_iter()
            .map(|artifact| artifact.relative_path)
            .collect();
        let entry = self.store.append_entry(
            channel_id,
            Some(run_id),
            ChannelEntryType::AgentPost,
            agent_id,
            serde_json::json!({
                "text": text,
                "success": success,
                "outcome": outcome,
                "artifacts": artifacts,
                "messages": messages,
            }),
        )?;
        update_turn(
            &self.storage,
            run_id,
            agent_id,
            AgentTurnStatus::Completed,
            Some(&entry.id),
            "",
            &now,
        )?;
        Ok(())
    }

    /// Fake / executor: record a speaker result without a model.
    pub fn finish_speaker(
        &self,
        run_id: &str,
        agent_id: &str,
        output: SpeakerOutput,
    ) -> Result<ChannelRun> {
        let run = self.store.run(run_id)?;
        if !run.status.is_executing() {
            bail!("run '{run_id}' is not executing");
        }
        let now = self.clock.now_rfc3339();
        match output {
            SpeakerOutput::Reply { text, messages } => {
                self.record_speaker_post(
                    run_id,
                    &run.channel_id,
                    agent_id,
                    &text,
                    "completed",
                    true,
                    &messages,
                )?;
            }
            SpeakerOutput::Pass => {
                update_turn(
                    &self.storage,
                    run_id,
                    agent_id,
                    AgentTurnStatus::Passed,
                    None,
                    "",
                    &now,
                )?;
            }
            SpeakerOutput::ChangesRequested { text, messages } => {
                self.record_speaker_post(
                    run_id,
                    &run.channel_id,
                    agent_id,
                    &text,
                    "changes_requested",
                    true,
                    &messages,
                )?;
                enqueue_rework(&self.storage, &run)?;
            }
            SpeakerOutput::Blocked { text, messages } => {
                self.record_speaker_post(
                    run_id,
                    &run.channel_id,
                    agent_id,
                    &text,
                    "blocked",
                    true,
                    &messages,
                )?;
                enqueue_rework(&self.storage, &run)?;
            }
            SpeakerOutput::Fail { error } => {
                let error = super::user_facing_run_error(&error);
                let entry = self.store.append_entry(
                    &run.channel_id,
                    Some(run_id),
                    ChannelEntryType::AgentPost,
                    agent_id,
                    serde_json::json!({ "success": false, "error": error }),
                )?;
                update_turn(
                    &self.storage,
                    run_id,
                    agent_id,
                    AgentTurnStatus::Failed,
                    Some(&entry.id),
                    &error,
                    &now,
                )?;
                cancel_remaining_turns(&self.storage, run_id, &now)?;
                let turns = load_turns(&self.storage, run_id)?;
                let status = terminal_from_turns(&turns);
                let outcome = outcome_from_turns(&turns);
                return persist_terminal(&self.store, run_id, status, &outcome, &now);
            }
        }
        if let Some(next) = next_queued_turn(&self.storage, run_id)? {
            set_current_speaker(&self.storage, run_id, &next.agent_id, &now)?;
            mark_turn_running(&self.storage, &next.id, &now)?;
            Ok(self.store.run(run_id)?)
        } else {
            let turns = load_turns(&self.storage, run_id)?;
            let status = terminal_from_turns(&turns);
            let outcome = outcome_from_turns(&turns);
            let finished = persist_terminal(&self.store, run_id, status, &outcome, &now)?;
            self.promote_next_queued(&run.channel_id)?;
            Ok(finished)
        }
    }

    pub fn recover_interrupted(&self) -> Result<Vec<String>> {
        let now = self.clock.now_rfc3339();
        let db = self.storage.conn();
        let mut statement = db.prepare(&format!(
            "SELECT id FROM channel_runs WHERE status IN ({EXECUTING_STATUSES})"
        ))?;
        let ids = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        drop(db);
        let mut channel_ids = HashSet::new();
        for id in &ids {
            let turns = load_turns(&self.storage, id)?;
            let status = if turns
                .iter()
                .any(|turn| turn.status == AgentTurnStatus::Completed)
            {
                ChannelRunStatus::Interrupted
            } else {
                ChannelRunStatus::Failed
            };
            interrupt_open_turns(&self.storage, id, &now)?;
            self.store
                .set_run_status(id, status, "interrupted by process restart")?;
            let channel_id = self.store.run(id)?.channel_id;
            let _ = self.store.append_entry(
                &channel_id,
                Some(id),
                ChannelEntryType::RunStatus,
                SYSTEM_AUTHOR,
                serde_json::json!({ "text": "Run interrupted", "status": status.as_str() }),
            );
            channel_ids.insert(channel_id);
        }
        for channel_id in channel_ids {
            self.promote_next_queued(&channel_id)?;
        }
        Ok(ids)
    }

    pub fn set_live_turn(&self, channel_id: &str, turn: LiveTurn) {
        let mut live = self.live.lock();
        let state = live.entry(channel_id.to_string()).or_insert(LiveState {
            revision: 0,
            turns: Vec::new(),
        });
        state.revision = state.revision.saturating_add(1);
        let mut next = turn;
        next.overlay_revision = state.revision;
        if let Some(existing) = state
            .turns
            .iter_mut()
            .find(|candidate| candidate.turn_id == next.turn_id)
        {
            *existing = next;
        } else {
            state.turns.push(next);
        }
    }

    fn create_channel(
        &self,
        title: String,
        agent_ids: Vec<String>,
        lead_agent_id: String,
        project_id: Option<String>,
        idempotency_key: String,
    ) -> Result<CommandOutcome> {
        if let Some(existing) = load_idempotent(&self.storage, &idempotency_key)? {
            return Ok(existing);
        }
        let channel = self.store.create(CreateChannel {
            title,
            project_id: project_id.unwrap_or_default(),
            agent_ids,
            lead_agent_id,
        })?;
        let outcome = CommandOutcome::ChannelCreated {
            channel_id: channel.id,
        };
        save_idempotent(
            &self.storage,
            &idempotency_key,
            &outcome,
            &self.clock.now_rfc3339(),
        )?;
        Ok(outcome)
    }

    fn ensure_direct(
        &self,
        agent_id: String,
        project_id: String,
        idempotency_key: String,
    ) -> Result<CommandOutcome> {
        if let Some(existing) = load_idempotent(&self.storage, &idempotency_key)? {
            return Ok(existing);
        }
        let before = self.store.latest_direct(&agent_id, &project_id)?;
        let channel = self
            .store
            .open_latest_direct(&agent_id, Some(project_id.as_str()))?;
        let created = before
            .as_ref()
            .map(|existing| existing.id != channel.id)
            .unwrap_or(true);
        let outcome = CommandOutcome::DirectOpened {
            channel_id: channel.id,
            created,
        };
        save_idempotent(
            &self.storage,
            &idempotency_key,
            &outcome,
            &self.clock.now_rfc3339(),
        )?;
        Ok(outcome)
    }

    fn post_message(
        &self,
        channel_id: String,
        text: String,
        mentions: Vec<String>,
        idempotency_key: String,
        ask_everyone: Option<bool>,
    ) -> Result<CommandOutcome> {
        if let Some(existing) = load_idempotent(&self.storage, &idempotency_key)? {
            return Ok(existing);
        }
        if text.trim().is_empty() {
            bail!("message must not be empty");
        }
        let mut channel = self.store.get(&channel_id)?;
        let address_all = ask_everyone.unwrap_or(false) || super::text_addresses_all(&text);
        let mut extras = Vec::new();
        for agent_id in &mentions {
            if channel.member(agent_id).is_none() {
                let agent = crate::agent_registry::get(&self.storage, agent_id)
                    .with_context(|| format!("channel member '{agent_id}' does not exist"))?;
                extras.push((agent_id.clone(), agent.name));
            }
        }
        let now = self.clock.now_rfc3339();
        let mut profiles: Vec<MemberProfile> = channel
            .members
            .iter()
            .map(
                |member| match crate::agent_registry::get(&self.storage, &member.agent_id) {
                    Ok(agent) => MemberProfile::from_def(&agent),
                    Err(_) => MemberProfile::from_id(&member.agent_id),
                },
            )
            .collect();
        for (agent_id, _) in &extras {
            if !profiles.iter().any(|profile| profile.agent_id == *agent_id) {
                match crate::agent_registry::get(&self.storage, agent_id) {
                    Ok(agent) => profiles.push(MemberProfile::from_def(&agent)),
                    Err(_) => profiles.push(MemberProfile::from_id(agent_id)),
                }
            }
            if channel.member(agent_id).is_none() {
                channel.members.push(ChannelMembership {
                    channel_id: channel_id.clone(),
                    agent_id: agent_id.clone(),
                    role: MembershipRole::Member,
                    joined_at: now.clone(),
                });
            }
        }
        let mention_ids = if address_all {
            let mut ids: Vec<String> = channel
                .members
                .iter()
                .map(|member| member.agent_id.clone())
                .collect();
            for extra in &mentions {
                if !ids.iter().any(|id| id == extra) {
                    ids.push(extra.clone());
                }
            }
            ids
        } else {
            mentions
        };
        for member in &channel.members {
            if !profiles
                .iter()
                .any(|profile| profile.agent_id == member.agent_id)
            {
                profiles.push(MemberProfile::from_id(&member.agent_id));
            }
        }
        let plan = speaker_plan_classified(
            &channel,
            &mention_ids,
            &text,
            &profiles,
            self.classifier.as_deref(),
        )?;
        let mut db = self.storage.conn();
        let tx = db.transaction()?;
        for (agent_id, name) in &extras {
            let added = tx.execute(
                "INSERT OR IGNORE INTO channel_memberships (channel_id, agent_id, role, joined_at)
                 VALUES (?1, ?2, 'member', ?3)",
                params![channel_id, agent_id, now],
            )?;
            if added > 0 {
                append_entry_tx(
                    &tx,
                    &channel_id,
                    None,
                    ChannelEntryType::MembershipEvent,
                    SYSTEM_AUTHOR,
                    serde_json::json!({
                        "text": format!("{name} joined"),
                        "agent_id": agent_id,
                        "action": "joined",
                    }),
                )?;
            }
        }
        let channel = load_channel(&tx, &channel_id)?
            .with_context(|| format!("channel '{channel_id}' not found"))?;
        let user_post = append_entry_tx(
            &tx,
            &channel_id,
            None,
            ChannelEntryType::UserPost,
            USER_AUTHOR,
            serde_json::json!({ "text": text }),
        )?;
        touch_channel(&tx, &channel_id, &user_post.created_at)?;
        let (run_id, status, queue_position) =
            insert_run_tx(&tx, &channel, &user_post, &plan, &now)?;
        let first_turn_id = insert_turns_tx(&tx, &run_id, &plan)?;
        if status == ChannelRunStatus::Running {
            if let (Some(first), Some(turn_id)) = (plan.agent_ids.first(), first_turn_id) {
                tx.execute(
                    "UPDATE channel_runs SET current_speaker = ?1, updated_at = ?2 WHERE id = ?3",
                    params![first, now, run_id],
                )?;
                tx.execute(
                    "UPDATE channel_agent_turns SET status = 'running', started_at = ?1 WHERE id = ?2",
                    params![now, turn_id],
                )?;
            }
        }
        let outcome = CommandOutcome::PostAccepted {
            entry_id: user_post.id,
            run_id: run_id.clone(),
            queue_position,
        };
        let outcome_json = serde_json::to_string(&outcome)?;
        match save_idempotent_tx(&tx, &idempotency_key, &outcome_json, &now) {
            Ok(()) => tx.commit()?,
            Err(error) if is_unique_constraint(&error) => {
                drop(tx);
                drop(db);
                return load_idempotent(&self.storage, &idempotency_key)?
                    .context("idempotent post outcome missing");
            }
            Err(error) => return Err(error.into()),
        }
        drop(db);
        if status == ChannelRunStatus::Running {
            self.schedule_run(run_id);
        }
        Ok(outcome)
    }

    fn stop_run(&self, channel_id: &str, run_id: Option<String>) -> Result<CommandOutcome> {
        let run = match run_id {
            Some(id) => self.store.run(&id)?,
            None => self
                .store
                .active_run(channel_id)?
                .with_context(|| format!("channel '{channel_id}' has no executing run"))?,
        };
        if run.channel_id != channel_id {
            bail!("run '{}' does not belong to channel '{channel_id}'", run.id);
        }
        if run.status.is_terminal() {
            return Ok(CommandOutcome::RunStopped {
                run_id: run.id,
                status: run.status,
            });
        }
        self.cancel_run_token(&run.id);
        let now = self.clock.now_rfc3339();
        if run.status == ChannelRunStatus::Queued {
            cancel_remaining_turns(&self.storage, &run.id, &now)?;
            let finished = persist_terminal(
                &self.store,
                &run.id,
                ChannelRunStatus::Cancelled,
                &RunOutcome::default(),
                &now,
            )?;
            return Ok(CommandOutcome::RunStopped {
                run_id: finished.id,
                status: finished.status,
            });
        }
        cancel_remaining_turns(&self.storage, &run.id, &now)?;
        let turns = load_turns(&self.storage, &run.id)?;
        let outcome = outcome_from_turns(&turns);
        let finished = persist_terminal(
            &self.store,
            &run.id,
            ChannelRunStatus::Cancelled,
            &outcome,
            &now,
        )?;
        self.promote_next_queued(channel_id)?;
        Ok(CommandOutcome::RunStopped {
            run_id: finished.id,
            status: finished.status,
        })
    }

    fn retry_turn(&self, channel_id: &str, run_id: &str, turn_id: &str) -> Result<CommandOutcome> {
        let run = self.store.run(run_id)?;
        if run.channel_id != channel_id {
            bail!("run '{run_id}' does not belong to channel '{channel_id}'");
        }
        if run.status != ChannelRunStatus::Interrupted && run.status != ChannelRunStatus::Failed {
            bail!("only interrupted or failed runs can be retried");
        }
        let now = self.clock.now_rfc3339();
        let turns = load_turns(&self.storage, run_id)?;
        let Some(turn) = turns.iter().find(|turn| turn.id == turn_id) else {
            bail!("turn '{turn_id}' not found");
        };
        if self.store.active_run(channel_id)?.is_some() {
            reset_turn_queued(&self.storage, &turn.id)?;
            set_run_queued(
                &self.storage,
                run_id,
                next_queue_position(&self.storage, channel_id)?,
                &now,
            )?;
        } else {
            reset_turn_queued(&self.storage, &turn.id)?;
            self.store
                .set_run_status(run_id, ChannelRunStatus::Running, "")?;
            set_current_speaker(&self.storage, run_id, &turn.agent_id, &now)?;
            mark_turn_running(&self.storage, &turn.id, &now)?;
            self.schedule_run(run_id.to_string());
        }
        Ok(CommandOutcome::TurnRetryAccepted {
            run_id: run_id.to_string(),
            turn_id: turn_id.to_string(),
        })
    }

    fn resolve_approval(&self, channel_id: &str, run_id: &str) -> Result<CommandOutcome> {
        let run = self.store.run(run_id)?;
        if run.channel_id != channel_id {
            bail!("run '{run_id}' does not belong to channel '{channel_id}'");
        }
        if run.status == ChannelRunStatus::Interrupted || run.status.is_terminal() {
            bail!("approval is no longer valid for this run");
        }
        if run.status != ChannelRunStatus::WaitingApproval {
            bail!("run '{run_id}' is not waiting for approval");
        }
        self.store
            .set_run_status(run_id, ChannelRunStatus::Running, "")?;
        Ok(CommandOutcome::ApprovalResolved {
            run_id: run_id.to_string(),
        })
    }

    fn provide_input(&self, channel_id: &str, run_id: &str) -> Result<CommandOutcome> {
        let run = self.store.run(run_id)?;
        if run.channel_id != channel_id {
            bail!("run '{run_id}' does not belong to channel '{channel_id}'");
        }
        if run.status == ChannelRunStatus::Interrupted || run.status.is_terminal() {
            bail!("input is no longer valid for this run");
        }
        self.store
            .set_run_status(run_id, ChannelRunStatus::Running, "")?;
        Ok(CommandOutcome::InputProvided {
            run_id: run_id.to_string(),
        })
    }

    fn mark_read(&self, channel_id: &str, sequence: i64) -> Result<CommandOutcome> {
        let now = self.clock.now_rfc3339();
        {
            let db = self.storage.conn();
            db.execute(
                "UPDATE agent_conversations
                 SET last_read_sequence = MAX(last_read_sequence, ?1), updated_at = ?2
                 WHERE id = ?3",
                params![sequence, now, channel_id],
            )?;
        }
        let last_read = last_read_sequence(&self.storage, channel_id)?;
        Ok(CommandOutcome::ReadUpdated {
            last_read_sequence: last_read,
        })
    }

    fn promote_next_queued(&self, channel_id: &str) -> Result<()> {
        if self.store.active_run(channel_id)?.is_some() {
            return Ok(());
        }
        let Some(next) = self.queued_runs(channel_id)?.into_iter().next() else {
            return Ok(());
        };
        let now = self.clock.now_rfc3339();
        self.store
            .set_run_status(&next.run_id, ChannelRunStatus::Running, "")?;
        if let Some(first) = load_turns(&self.storage, &next.run_id)?
            .into_iter()
            .find(|turn| turn.status == AgentTurnStatus::Queued)
        {
            set_current_speaker(&self.storage, &next.run_id, &first.agent_id, &now)?;
            mark_turn_running(&self.storage, &first.id, &now)?;
        }
        self.schedule_run(next.run_id);
        Ok(())
    }

    fn run_view(&self, run: &ChannelRun) -> Result<RunView> {
        let turns = load_turns(&self.storage, &run.id)?;
        let outcome = if run.outcome_json.is_empty() {
            None
        } else {
            serde_json::from_str(&run.outcome_json).ok()
        };
        Ok(RunView {
            run: run.clone(),
            turns,
            outcome,
        })
    }

    fn queued_runs(&self, channel_id: &str) -> Result<Vec<QueuedRunView>> {
        let db = self.storage.conn();
        let mut statement = db.prepare(
            "SELECT id, request_entry_id, queue_position, created_at, speaker_plan_json
             FROM channel_runs
             WHERE channel_id = ?1 AND status = 'queued'
             ORDER BY queue_position ASC, created_at ASC",
        )?;
        let rows = statement
            .query_map(params![channel_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(
                |(run_id, request_entry_id, queue_position, enqueued_at, plan)| {
                    let speaker_plan_snapshot = if plan.is_empty() {
                        super::SpeakerPlan {
                            agent_ids: Vec::new(),
                            optional_reply: false,
                            mode: super::ChannelRunMode::Discussion,
                        }
                    } else {
                        serde_json::from_str(&plan).unwrap_or(super::SpeakerPlan {
                            agent_ids: Vec::new(),
                            optional_reply: false,
                            mode: super::ChannelRunMode::Discussion,
                        })
                    };
                    Ok(QueuedRunView {
                        run_id,
                        request_entry_id,
                        queue_position,
                        enqueued_at,
                        speaker_plan_snapshot,
                    })
                },
            )
            .collect()
    }

    fn list_item(&self, channel: &Channel) -> Result<ChannelListItem> {
        let entries = self.store.entries(&channel.id)?;
        let last = entries.last();
        let last_read = last_read_sequence(&self.storage, &channel.id)?;
        let executing = self.store.active_run(&channel.id)?;
        let queued = self.queued_runs(&channel.id)?;
        let needs_user_action = executing.as_ref().is_some_and(|run| {
            matches!(
                run.status,
                ChannelRunStatus::WaitingApproval | ChannelRunStatus::WaitingInput
            )
        });
        Ok(ChannelListItem {
            channel_id: channel.id.clone(),
            title: super::resolved_title(channel, &self.storage),
            is_direct: channel.is_direct(),
            lead_agent_id: channel.lead_agent_id.clone(),
            member_previews: channel
                .members
                .iter()
                .map(|member| member.agent_id.clone())
                .collect(),
            last_entry_preview: last.map(ChannelEntry::text).unwrap_or_default(),
            last_author: last.map(|entry| entry.author.clone()).unwrap_or_default(),
            last_activity_at: channel.updated_at.clone(),
            unread_count: unread_from(&entries, last_read),
            run_state: executing
                .map(|run| run.status.as_str().to_string())
                .or_else(|| {
                    queued
                        .first()
                        .map(|_| ChannelRunStatus::Queued.as_str().to_string())
                })
                .unwrap_or_else(|| "idle".into()),
            queue_depth: queued.len() as u32,
            needs_user_action,
        })
    }
}

#[derive(Debug, Clone)]
pub enum SpeakerOutput {
    Reply {
        text: String,
        messages: Vec<Message>,
    },
    Pass,
    ChangesRequested {
        text: String,
        messages: Vec<Message>,
    },
    Blocked {
        text: String,
        messages: Vec<Message>,
    },
    Fail {
        error: String,
    },
}

impl SpeakerOutput {
    pub fn reply(text: impl Into<String>) -> Self {
        Self::Reply {
            text: text.into(),
            messages: Vec::new(),
        }
    }
}

fn pending_from(active: &Option<RunView>, _channel: &Channel) -> Vec<PendingAction> {
    let Some(active) = active else {
        return Vec::new();
    };
    match active.run.status {
        ChannelRunStatus::WaitingApproval => vec![PendingAction {
            kind: "approval".into(),
            run_id: active.run.id.clone(),
            turn_id: None,
            prompt: "Approval required".into(),
        }],
        ChannelRunStatus::WaitingInput => vec![PendingAction {
            kind: "input".into(),
            run_id: active.run.id.clone(),
            turn_id: None,
            prompt: "Input required".into(),
        }],
        _ => Vec::new(),
    }
}

fn unread_from(entries: &[ChannelEntry], last_read: i64) -> u32 {
    entries
        .iter()
        .filter(|entry| {
            if entry.sequence <= last_read {
                return false;
            }
            match entry.entry_type {
                ChannelEntryType::AgentPost
                | ChannelEntryType::ApprovalRequest
                | ChannelEntryType::InputRequest => true,
                ChannelEntryType::RunStatus => entry
                    .payload
                    .get("status")
                    .and_then(|value| value.as_str())
                    .is_some_and(|status| {
                        matches!(status, "failed" | "interrupted" | "completed_with_errors")
                    }),
                _ => false,
            }
        })
        .count() as u32
}

fn last_read_sequence(storage: &Storage, channel_id: &str) -> Result<i64> {
    let db = storage.conn();
    db.query_row(
        "SELECT last_read_sequence FROM agent_conversations WHERE id = ?1",
        params![channel_id],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

fn load_idempotent(storage: &Storage, key: &str) -> Result<Option<CommandOutcome>> {
    if key.is_empty() {
        return Ok(None);
    }
    let db = storage.conn();
    let json: Option<String> = db
        .query_row(
            "SELECT outcome_json FROM channel_command_idempotency WHERE idempotency_key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()?;
    json.map(|json| serde_json::from_str(&json).context("idempotent outcome"))
        .transpose()
}

fn save_idempotent(
    storage: &Storage,
    key: &str,
    outcome: &CommandOutcome,
    now: &str,
) -> Result<()> {
    if key.is_empty() {
        return Ok(());
    }
    let db = storage.conn();
    db.execute(
        "INSERT OR IGNORE INTO channel_command_idempotency
         (idempotency_key, outcome_json, created_at) VALUES (?1, ?2, ?3)",
        params![key, serde_json::to_string(outcome)?, now],
    )?;
    Ok(())
}

fn save_idempotent_tx(
    tx: &Transaction<'_>,
    key: &str,
    outcome_json: &str,
    now: &str,
) -> std::result::Result<(), rusqlite::Error> {
    if key.is_empty() {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO channel_command_idempotency
         (idempotency_key, outcome_json, created_at) VALUES (?1, ?2, ?3)",
        params![key, outcome_json, now],
    )?;
    Ok(())
}

fn is_unique_constraint(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(err, _)
            if err.code == rusqlite::ErrorCode::ConstraintViolation
                || err.extended_code == 2067
    )
}

fn next_queue_position(storage: &Storage, channel_id: &str) -> Result<i64> {
    let db = storage.conn();
    next_queue_position_on(&db, channel_id)
}

fn next_queue_position_on(db: &rusqlite::Connection, channel_id: &str) -> Result<i64> {
    let max: i64 = db.query_row(
        "SELECT COALESCE(MAX(queue_position), -1) FROM channel_runs
         WHERE channel_id = ?1 AND status = 'queued'",
        params![channel_id],
        |row| row.get(0),
    )?;
    Ok(max + 1)
}

fn insert_run_tx(
    tx: &Transaction<'_>,
    channel: &Channel,
    request: &ChannelEntry,
    plan: &super::SpeakerPlan,
    now: &str,
) -> Result<(String, ChannelRunStatus, i64)> {
    let id = uuid::Uuid::new_v4().to_string();
    let plan_json = serde_json::to_string(plan)?;
    let participants_json = serde_json::to_string(&plan.agent_ids)?;
    let goal = request.text();
    match insert_run_row(
        tx,
        &id,
        channel,
        ChannelRunStatus::Running,
        &goal,
        now,
        &request.id,
        0,
        &plan_json,
        &participants_json,
    ) {
        Ok(_) => Ok((id, ChannelRunStatus::Running, 0)),
        Err(error) if is_unique_constraint(&error) => {
            let queue_position = next_queue_position_on(tx, &channel.id)?;
            insert_run_row(
                tx,
                &id,
                channel,
                ChannelRunStatus::Queued,
                &goal,
                now,
                &request.id,
                queue_position,
                &plan_json,
                &participants_json,
            )?;
            Ok((id, ChannelRunStatus::Queued, queue_position))
        }
        Err(error) => Err(error.into()),
    }
}

fn insert_run_row(
    tx: &Transaction<'_>,
    id: &str,
    channel: &Channel,
    status: ChannelRunStatus,
    goal: &str,
    now: &str,
    request_id: &str,
    queue_position: i64,
    plan_json: &str,
    participants_json: &str,
) -> rusqlite::Result<usize> {
    tx.execute(
        "INSERT INTO channel_runs
         (id, channel_id, lead_agent_id, status, goal, max_messages, messages_used,
          max_turns, turns_used, max_hops, hops_used, summary, error, workspace_id,
          created_at, updated_at, completed_at, request_entry_id, queue_position,
          current_speaker, speaker_plan_json, lead_at_start, participants_json, outcome_json)
         VALUES (?1, ?2, ?3, ?4, ?5, 32, 0, 16, 0, 12, 0, '', '', '', ?6, ?6, NULL,
                 ?7, ?8, '', ?9, ?3, ?10, '')",
        params![
            id,
            channel.id,
            channel.lead_agent_id,
            status.as_str(),
            goal,
            now,
            request_id,
            queue_position,
            plan_json,
            participants_json,
        ],
    )
}

fn insert_turns_tx(
    tx: &Transaction<'_>,
    run_id: &str,
    plan: &super::SpeakerPlan,
) -> Result<Option<String>> {
    let mut first_id = None;
    for (ordinal, agent_id) in plan.agent_ids.iter().enumerate() {
        let id = uuid::Uuid::new_v4().to_string();
        if ordinal == 0 {
            first_id = Some(id.clone());
        }
        let kind = if ordinal == 0 || !plan.optional_reply {
            AgentTurnKind::Required
        } else {
            AgentTurnKind::Optional
        };
        tx.execute(
            "INSERT INTO channel_agent_turns
             (id, run_id, agent_id, ordinal, required, status, started_at, completed_at, agent_post_id, error)
             VALUES (?1, ?2, ?3, ?4, ?5, 'queued', NULL, NULL, NULL, '')",
            params![
                id,
                run_id,
                agent_id,
                ordinal as i64,
                i64::from(kind == AgentTurnKind::Required),
            ],
        )?;
    }
    Ok(first_id)
}

const MAX_IMPLEMENTER_CYCLES: usize = 3;

fn enqueue_rework(storage: &Storage, run: &ChannelRun) -> Result<()> {
    let implementer = if run.lead_at_start.is_empty() {
        run.lead_agent_id.clone()
    } else {
        run.lead_at_start.clone()
    };
    let turns = load_turns(storage, &run.id)?;
    let cycles = turns
        .iter()
        .filter(|turn| {
            turn.agent_id == implementer
                && matches!(
                    turn.status,
                    AgentTurnStatus::Completed | AgentTurnStatus::Passed | AgentTurnStatus::Failed
                )
        })
        .count();
    if cycles >= MAX_IMPLEMENTER_CYCLES {
        return Ok(());
    }
    if turns.iter().any(|turn| {
        turn.agent_id == implementer
            && matches!(
                turn.status,
                AgentTurnStatus::Queued | AgentTurnStatus::Running
            )
    }) {
        return Ok(());
    }
    let ordinal = turns.iter().map(|turn| turn.ordinal).max().unwrap_or(-1) + 1;
    let id = uuid::Uuid::new_v4().to_string();
    let db = storage.conn();
    db.execute(
        "INSERT INTO channel_agent_turns
         (id, run_id, agent_id, ordinal, required, status, started_at, completed_at, agent_post_id, error)
         VALUES (?1, ?2, ?3, ?4, 1, 'queued', NULL, NULL, NULL, '')",
        params![id, run.id, implementer, ordinal],
    )?;
    Ok(())
}

fn load_turns(storage: &Storage, run_id: &str) -> Result<Vec<AgentTurnLedger>> {
    let db = storage.conn();
    let mut statement = db.prepare(
        "SELECT id, run_id, agent_id, ordinal, required, status, started_at, completed_at,
                agent_post_id, error
         FROM channel_agent_turns WHERE run_id = ?1 ORDER BY ordinal ASC",
    )?;
    let turns = statement
        .query_map(params![run_id], |row| {
            let required: i64 = row.get(4)?;
            let status: String = row.get(5)?;
            Ok(AgentTurnLedger {
                id: row.get(0)?,
                run_id: row.get(1)?,
                agent_id: row.get(2)?,
                ordinal: row.get(3)?,
                kind: if required != 0 {
                    AgentTurnKind::Required
                } else {
                    AgentTurnKind::Optional
                },
                status: AgentTurnStatus::parse(&status).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        5,
                        rusqlite::types::Type::Text,
                        error.into(),
                    )
                })?,
                started_at: row.get(6)?,
                completed_at: row.get(7)?,
                agent_post_id: row.get(8)?,
                error: row.get(9)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(turns)
}

fn update_turn(
    storage: &Storage,
    run_id: &str,
    agent_id: &str,
    status: AgentTurnStatus,
    agent_post_id: Option<&str>,
    error: &str,
    now: &str,
) -> Result<()> {
    let db = storage.conn();
    db.execute(
        "UPDATE channel_agent_turns
         SET status = ?1, completed_at = ?2, agent_post_id = ?3, error = ?4
         WHERE run_id = ?5 AND agent_id = ?6 AND status IN ('queued', 'running')",
        params![status.as_str(), now, agent_post_id, error, run_id, agent_id],
    )?;
    Ok(())
}

fn next_queued_turn(storage: &Storage, run_id: &str) -> Result<Option<AgentTurnLedger>> {
    Ok(load_turns(storage, run_id)?
        .into_iter()
        .find(|turn| turn.status == AgentTurnStatus::Queued))
}

fn mark_turn_running(storage: &Storage, turn_id: &str, now: &str) -> Result<()> {
    let db = storage.conn();
    db.execute(
        "UPDATE channel_agent_turns SET status = 'running', started_at = ?1 WHERE id = ?2",
        params![now, turn_id],
    )?;
    Ok(())
}

fn reset_turn_queued(storage: &Storage, turn_id: &str) -> Result<()> {
    let db = storage.conn();
    db.execute(
        "UPDATE channel_agent_turns
         SET status = 'queued', started_at = NULL, completed_at = NULL, error = ''
         WHERE id = ?1",
        params![turn_id],
    )?;
    Ok(())
}

fn set_run_queued(storage: &Storage, run_id: &str, position: i64, now: &str) -> Result<()> {
    let db = storage.conn();
    db.execute(
        "UPDATE channel_runs SET status = 'queued', queue_position = ?1, updated_at = ?2 WHERE id = ?3",
        params![position, now, run_id],
    )?;
    Ok(())
}

fn set_current_speaker(storage: &Storage, run_id: &str, agent_id: &str, now: &str) -> Result<()> {
    let db = storage.conn();
    db.execute(
        "UPDATE channel_runs SET current_speaker = ?1, updated_at = ?2 WHERE id = ?3",
        params![agent_id, now, run_id],
    )?;
    Ok(())
}

fn cancel_remaining_turns(storage: &Storage, run_id: &str, now: &str) -> Result<()> {
    let db = storage.conn();
    db.execute(
        "UPDATE channel_agent_turns
         SET status = 'cancelled', completed_at = ?1
         WHERE run_id = ?2 AND status IN ('queued', 'running')",
        params![now, run_id],
    )?;
    Ok(())
}

fn interrupt_open_turns(storage: &Storage, run_id: &str, now: &str) -> Result<()> {
    let db = storage.conn();
    db.execute(
        "UPDATE channel_agent_turns
         SET status = 'interrupted', completed_at = ?1
         WHERE run_id = ?2 AND status IN ('queued', 'running')",
        params![now, run_id],
    )?;
    Ok(())
}

fn persist_terminal(
    store: &ChannelStore,
    run_id: &str,
    status: ChannelRunStatus,
    outcome: &RunOutcome,
    now: &str,
) -> Result<ChannelRun> {
    let summary = outcome.summary_text();
    {
        let db = store.storage().conn();
        db.execute(
            "UPDATE channel_runs
             SET status = ?1, summary = ?2, outcome_json = ?3, updated_at = ?4, completed_at = ?4
             WHERE id = ?5",
            params![
                status.as_str(),
                summary,
                serde_json::to_string(outcome)?,
                now,
                run_id
            ],
        )?;
    }
    store.run(run_id)
}

fn terminal_from_turns(turns: &[AgentTurnLedger]) -> ChannelRunStatus {
    let any_success = turns
        .iter()
        .any(|turn| turn.status == AgentTurnStatus::Completed);
    let any_fail = turns
        .iter()
        .any(|turn| turn.status == AgentTurnStatus::Failed);
    if any_fail && any_success {
        ChannelRunStatus::CompletedWithErrors
    } else if any_fail {
        ChannelRunStatus::Failed
    } else {
        ChannelRunStatus::Completed
    }
}

fn outcome_from_turns(turns: &[AgentTurnLedger]) -> RunOutcome {
    let mut outcome = RunOutcome::default();
    for turn in turns {
        match turn.status {
            AgentTurnStatus::Completed => {
                if let Some(id) = &turn.agent_post_id {
                    outcome.successful_post_ids.push(id.clone());
                    outcome.final_post_id = Some(id.clone());
                }
            }
            AgentTurnStatus::Failed => outcome.failed_agents.push(turn.agent_id.clone()),
            AgentTurnStatus::Passed => outcome.passed_agents.push(turn.agent_id.clone()),
            AgentTurnStatus::Cancelled | AgentTurnStatus::Interrupted => {
                outcome.cancelled_agents.push(turn.agent_id.clone())
            }
            AgentTurnStatus::Queued | AgentTurnStatus::Running => {}
        }
    }
    outcome
}

fn completed_prior_run_ids(storage: &Storage, run: &ChannelRun) -> Result<Vec<String>> {
    let db = storage.conn();
    let request_seq: i64 = if run.request_entry_id.is_empty() {
        0
    } else {
        db.query_row(
            "SELECT sequence FROM channel_entries WHERE id = ?1",
            params![run.request_entry_id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0)
    };
    let mut statement = db.prepare(
        "SELECT run.id FROM channel_runs AS run
         JOIN channel_entries AS request ON request.id = run.request_entry_id
         WHERE run.channel_id = ?1
           AND run.id != ?2
           AND run.status IN ('completed', 'completed_with_errors', 'failed', 'cancelled', 'interrupted')
           AND request.sequence < ?3",
    )?;
    let ids = statement
        .query_map(params![run.channel_id, run.id, request_seq], |row| {
            row.get(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(ids)
}
