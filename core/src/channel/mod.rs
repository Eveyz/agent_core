//! Channel is the user-visible collaboration space. Agents are members.
//!
//! `agent_conversations.id` is the Channel id so existing A2A foreign keys keep
//! working. Direct Chat is a Channel with one membership; Team has more.

mod coordinate;
mod driver;
mod projection;
mod room;
mod speakers;
mod store;
mod tools;
mod workspace_lease;

pub use coordinate::{
    COLLABORATION_CONTRACT, ClassifiedIntent, CoordinationDecision, CoordinationInput,
    IntentClassifier, MemberProfile, ModelIntentClassifier, ROOM_TALK_CONTRACT, coordinate,
    coordinate_with, coordinate_with_history, coordinator_model_key, infer_roles,
    parse_classified_intent,
};
pub use driver::{
    ChannelDriver, ChannelEventSink, NoopChannelEventSink, TurnEventRegistration,
};
pub use projection::{
    AgentTurnContext, ChannelContext, ProjectedTurnInput, RunContext, causal_entries, project,
    project_enriched,
};
pub use room::{
    AgentTurnKind, AgentTurnLedger, AgentTurnStatus, ChannelCommand, ChannelListItem,
    ChannelListPage, ChannelRoom, CommandOutcome, FakeExecutor, ListScope, LiveTurn, ObserveCursor,
    PendingAction, QueuedRunView, ReadState, RoomDelta, RoomExecutor, RoomSnapshot, RunOutcome,
    RunView, SpeakerOutput, SystemClock,
};
pub use speakers::{
    AgentTurnAssignment, ChannelRunMode, DISCUSSION_MAX_ROUNDS, PriorSpeaker, SpeakerPlan,
    TurnOutcome, dynamic_round_brief, group_room_orchestration,
    group_room_orchestration_with_prior, is_silent_reply, mentioned_member_ids,
    order_round_speakers, parse_turn_outcome, resolve_responders, resolve_run_mode,
    sequential_review_orchestration, speaker_assignment, speaker_plan, speaker_plan_classified,
    speaker_plan_classified_with_history, speaker_plan_with, static_channel_orchestration,
    strip_outcome_from_messages, text_addresses_all, visible_turn_text,
};
pub use store::ChannelStore;
pub use tools::{
    ChannelToolContext, ChannelTurnSignals, HandoffRequest, register_channel_tools,
};
pub use workspace_lease::{
    WorkspaceAccess, WorkspaceLease, WorkspaceLeaseManager, access_for_agent,
};

/// Defaults for one ChannelRun. The workspace lease must not use a tighter cap.
pub const CHANNEL_RUN_MAX_MESSAGES: u32 = 32;
pub const CHANNEL_RUN_MAX_TURNS: u32 = 10;
pub const CHANNEL_RUN_MAX_HOPS: u8 = 12;
/// Hard DAG depth cap for `handoff_to` chains (`Lead(0) -> Specialist(1) -> Specialist(2)`).
pub const MAX_HANDOFF_DEPTH: u8 = 2;

pub fn default_collaboration_mode() -> String {
    "lead".to_string()
}

/// Map executor failures onto Channel-facing copy. Users never see "swarm".
pub fn user_facing_run_error(error: impl std::fmt::Display) -> String {
    let text = error.to_string();
    if text.contains("already has an open run") {
        "Queued behind channel run".into()
    } else if text.contains("workspace is occupied") {
        "Waiting for workspace".into()
    } else if text.contains("turn budget exhausted") {
        "This run ran out of turns".into()
    } else if text.contains("message budget exhausted") {
        "This run ran out of messages".into()
    } else if text.contains("hop budget exhausted") {
        "This run ran out of forwarding steps".into()
    } else if text.contains("swarm") || text.contains("Swarm") {
        text.replace("swarm ", "").replace("Swarm ", "")
    } else {
        text
    }
}

pub(crate) use store::append_entry_tx;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::memory::storage::Storage;

pub const USER_AUTHOR: &str = "user";
pub const SYSTEM_AUTHOR: &str = "system";
const RECENT_ENTRY_LIMIT: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MembershipRole {
    Lead,
    Member,
}

impl MembershipRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lead => "lead",
            Self::Member => "member",
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "lead" => Ok(Self::Lead),
            "member" => Ok(Self::Member),
            other => bail!("unknown channel membership role '{other}'"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelMembership {
    pub channel_id: String,
    pub agent_id: String,
    pub role: MembershipRole,
    pub joined_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelEntryType {
    UserPost,
    AgentPost,
    DelegationCard,
    ApprovalRequest,
    InputRequest,
    RunStatus,
    MembershipEvent,
}

impl ChannelEntryType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UserPost => "user_post",
            Self::AgentPost => "agent_post",
            Self::DelegationCard => "delegation_card",
            Self::ApprovalRequest => "approval_request",
            Self::InputRequest => "input_request",
            Self::RunStatus => "run_status",
            Self::MembershipEvent => "membership_event",
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "user_post" => Ok(Self::UserPost),
            "agent_post" => Ok(Self::AgentPost),
            "delegation_card" => Ok(Self::DelegationCard),
            "approval_request" => Ok(Self::ApprovalRequest),
            "input_request" => Ok(Self::InputRequest),
            "run_status" => Ok(Self::RunStatus),
            "membership_event" => Ok(Self::MembershipEvent),
            other => bail!("unknown channel entry type '{other}'"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelRunStatus {
    Queued,
    Running,
    WaitingAgent,
    WaitingWorkspace,
    WaitingApproval,
    WaitingInput,
    Completing,
    Cancelling,
    Completed,
    CompletedWithErrors,
    Failed,
    Cancelled,
    Interrupted,
}

impl ChannelRunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::WaitingAgent => "waiting_agent",
            Self::WaitingWorkspace => "waiting_workspace",
            Self::WaitingApproval => "waiting_approval",
            Self::WaitingInput => "waiting_input",
            Self::Completing => "completing",
            Self::Cancelling => "cancelling",
            Self::Completed => "completed",
            Self::CompletedWithErrors => "completed_with_errors",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "waiting_agent" => Ok(Self::WaitingAgent),
            "waiting_workspace" => Ok(Self::WaitingWorkspace),
            "waiting_approval" => Ok(Self::WaitingApproval),
            "waiting_input" => Ok(Self::WaitingInput),
            "completing" => Ok(Self::Completing),
            "cancelling" => Ok(Self::Cancelling),
            "completed" => Ok(Self::Completed),
            "completed_with_errors" => Ok(Self::CompletedWithErrors),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            "interrupted" => Ok(Self::Interrupted),
            other => bail!("unknown channel run status '{other}'"),
        }
    }

    pub fn is_executing(self) -> bool {
        matches!(
            self,
            Self::Running
                | Self::WaitingAgent
                | Self::WaitingWorkspace
                | Self::WaitingApproval
                | Self::WaitingInput
                | Self::Completing
                | Self::Cancelling
        )
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed
                | Self::CompletedWithErrors
                | Self::Failed
                | Self::Cancelled
                | Self::Interrupted
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelEntry {
    pub id: String,
    pub channel_id: String,
    pub run_id: Option<String>,
    pub entry_type: ChannelEntryType,
    pub author: String,
    pub payload: serde_json::Value,
    pub sequence: i64,
    pub created_at: String,
    pub updated_at: String,
}

impl ChannelEntry {
    pub fn text(&self) -> String {
        self.payload
            .get("text")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelRun {
    pub id: String,
    pub channel_id: String,
    pub lead_agent_id: String,
    pub status: ChannelRunStatus,
    pub goal: String,
    pub max_messages: u32,
    pub messages_used: u32,
    pub max_turns: u32,
    pub turns_used: u32,
    pub max_hops: u8,
    pub hops_used: u8,
    pub summary: String,
    pub error: String,
    pub workspace_id: String,
    pub request_entry_id: String,
    pub queue_position: i64,
    pub current_speaker: String,
    pub speaker_plan_json: String,
    pub lead_at_start: String,
    pub participants_json: String,
    pub outcome_json: String,
    pub created_at: String,
    pub updated_at: String,
    pub completed_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Channel {
    pub id: String,
    pub title: String,
    pub project_id: String,
    pub lead_agent_id: String,
    pub session_id: String,
    pub instructions: String,
    #[serde(default = "default_collaboration_mode")]
    pub collaboration_mode: String,
    pub unread_count: u32,
    pub created_at: String,
    pub updated_at: String,
    pub members: Vec<ChannelMembership>,
}

impl Channel {
    pub fn is_direct(&self) -> bool {
        self.members.len() <= 1
    }

    pub fn member(&self, agent_id: &str) -> Option<&ChannelMembership> {
        self.members
            .iter()
            .find(|member| member.agent_id == agent_id)
    }

    pub fn display_title(&self) -> String {
        let stored = self.title.trim();
        if !stored.is_empty() && stored != self.id && stored != self.lead_agent_id {
            return self.title.clone();
        }
        self.lead_agent_id.clone()
    }
}

fn title_is_placeholder(channel: &Channel) -> bool {
    let stored = channel.title.trim();
    stored.is_empty() || stored == channel.id || stored == channel.lead_agent_id
}

/// Recents and the chat header should show the persona name, not a UUID.
/// Direct chats always follow the live lead name. Team chats keep a real title.
pub fn resolved_title(channel: &Channel, storage: &Storage) -> String {
    if let Ok(agent) = crate::agent_registry::get(storage, &channel.lead_agent_id) {
        if channel.is_direct() || title_is_placeholder(channel) {
            return agent.name;
        }
    }
    let stored = channel.title.trim();
    if !stored.is_empty() {
        return stored.to_string();
    }
    channel.lead_agent_id.clone()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelArtifact {
    pub relative_path: String,
    pub size: u64,
    pub is_dir: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CreateChannel {
    pub title: String,
    pub project_id: String,
    pub agent_ids: Vec<String>,
    #[serde(default)]
    pub lead_agent_id: String,
}

/// Shared Channel Room Board (Grok-Bots style shared working state across all agents).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RoomBoard {
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub decisions: Vec<String>,
    #[serde(default)]
    pub open_questions: Vec<String>,
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default)]
    pub artifacts: Vec<String>,
    #[serde(default)]
    pub updated_by: String,
    #[serde(default)]
    pub updated_at: String,
}

impl RoomBoard {
    pub fn is_empty(&self) -> bool {
        self.goal.trim().is_empty()
            && self.status.trim().is_empty()
            && self.decisions.is_empty()
            && self.open_questions.is_empty()
            && self.notes.is_empty()
            && self.artifacts.is_empty()
    }

    pub fn render_markdown(&self) -> String {
        let mut lines = Vec::new();
        if !self.goal.trim().is_empty() {
            lines.push(format!("- Goal: {}", self.goal.trim()));
        }
        if !self.status.trim().is_empty() {
            lines.push(format!("- Status: {}", self.status.trim()));
        }
        if !self.decisions.is_empty() {
            lines.push(format!("- Decisions: {}", self.decisions.join("; ")));
        }
        if !self.open_questions.is_empty() {
            lines.push(format!(
                "- Open questions: {}",
                self.open_questions.join("; ")
            ));
        }
        if !self.notes.is_empty() {
            lines.push(format!("- Notes: {}", self.notes.join("; ")));
        }
        if !self.artifacts.is_empty() {
            lines.push(format!("- Artifacts: {}", self.artifacts.join(", ")));
        }
        if !self.updated_by.trim().is_empty() {
            lines.push(format!("(Last updated by {})", self.updated_by.trim()));
        }
        lines.join("\n")
    }
}

/// Execution workspace binding mode for a Channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ChannelWorkspaceMode {
    /// Dedicated per-channel scratch directory under `~/.agverse/channels/<id>/workspace`.
    #[default]
    Isolated,
    /// Directly bind to the linked project's canonical root directory (protected by `WorkspaceLeaseManager`).
    Project,
}

impl ChannelWorkspaceMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Isolated => "isolated",
            Self::Project => "project",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "project" => Self::Project,
            _ => Self::Isolated,
        }
    }
}

#[cfg(test)]
mod collaboration_tests;
#[cfg(test)]
mod room_tests;
#[cfg(test)]
mod tests;
