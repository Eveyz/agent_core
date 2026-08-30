use serde::{Deserialize, Serialize};

use crate::types::Message;

use super::{Channel, ChannelEntry, ChannelEntryType, ChannelRun, RECENT_ENTRY_LIMIT};

/// Entries a run may see: history through its UserPost, plus later posts from
/// already-completed earlier runs, plus this run's own posts. Later queued
/// UserPosts are excluded.
pub fn causal_entries(
    entries: &[ChannelEntry],
    request: &ChannelEntry,
    this_run_id: &str,
    completed_prior_run_ids: &[String],
) -> Vec<ChannelEntry> {
    entries
        .iter()
        .filter(|entry| {
            if entry.sequence <= request.sequence {
                return true;
            }
            if entry.run_id.as_deref() == Some(this_run_id) {
                return true;
            }
            entry
                .run_id
                .as_ref()
                .is_some_and(|run_id| completed_prior_run_ids.iter().any(|id| id == run_id))
        })
        .cloned()
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelContext {
    pub id: String,
    pub title: String,
    pub instructions: String,
    pub members: Vec<String>,
    pub current_lead: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunContext {
    pub id: String,
    pub status: String,
    pub goal: String,
    pub messages_remaining: u32,
    pub turns_remaining: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentTurnContext {
    pub agent_id: String,
    pub channel: ChannelContext,
    pub run: RunContext,
    pub request: String,
    pub delegation: Option<String>,
    pub timeline: Vec<ChannelEntry>,
    pub summary: String,
    pub artifacts: Vec<String>,
    pub memory: Vec<String>,
    pub workspace_path: String,
    pub workspace_access: String,
}

#[derive(Debug, Clone)]
pub struct ProjectedTurnInput {
    /// Runtime-owned Channel identity. Must be merged into the agent system
    /// prompt — never passed through `Subagent::with_history()`.
    pub trusted_system_context: String,
    pub history: Vec<Message>,
    pub artifacts: Vec<String>,
    pub workspace_path: String,
}

impl AgentTurnContext {
    pub fn to_projected_input(&self) -> ProjectedTurnInput {
        ProjectedTurnInput {
            trusted_system_context: self.system_block(),
            history: self.history_messages(),
            artifacts: self.artifacts.clone(),
            workspace_path: self.workspace_path.clone(),
        }
    }

    /// History only. Trusted Channel identity lives in `system_block()`.
    pub fn to_messages(&self) -> Vec<Message> {
        self.history_messages()
    }

    fn history_messages(&self) -> Vec<Message> {
        let skip_request = self.timeline.iter().rposition(|entry| {
            entry.entry_type == ChannelEntryType::UserPost && entry.text() == self.request
        });
        let mut messages = Vec::new();
        for (index, entry) in self.timeline.iter().enumerate() {
            if skip_request == Some(index) {
                // The runner still appends `request` as the current user turn.
                continue;
            }
            if entry.entry_type == ChannelEntryType::AgentPost && entry.author == self.agent_id {
                messages.push(Message::assistant(&entry.text()));
            } else if let Some(block) = render_entry(entry) {
                messages.push(Message::user(&block));
            }
        }
        if let Some(delegation) = &self.delegation {
            messages.push(Message::user(&format!(
                "Delegation from lead {}:\n{delegation}",
                self.channel.current_lead
            )));
        }
        messages
    }

    pub fn system_block(&self) -> String {
        let mut lines = vec![
            format!(
                "You are agent {} in channel {}.",
                self.agent_id, self.channel.title
            ),
            format!("Channel members: {}.", self.channel.members.join(", ")),
            format!("Current lead: {}.", self.channel.current_lead),
        ];
        if !self.channel.instructions.trim().is_empty() {
            lines.push(format!(
                "Channel instructions:\n{}",
                self.channel.instructions
            ));
        }
        if !self.summary.trim().is_empty() {
            lines.push(format!("Channel summary:\n{}", self.summary));
        }
        if !self.run.goal.trim().is_empty() {
            lines.push(format!("Current run goal: {}", self.run.goal));
        }
        lines.push(format!(
            "Run status: {}. Budgets remaining: {} messages, {} turns.",
            self.run.status, self.run.messages_remaining, self.run.turns_remaining
        ));
        if !self.workspace_path.is_empty() {
            lines.push(format!(
                "Workspace: {} ({})",
                self.workspace_path, self.workspace_access
            ));
        }
        if !self.artifacts.is_empty() {
            lines.push(format!(
                "Referenced artifacts: {}.",
                self.artifacts.join(", ")
            ));
        }
        if !self.memory.is_empty() {
            lines.push(format!("Agent memory:\n- {}", self.memory.join("\n- ")));
        }
        lines.push(
            "Only your own previous posts in this channel are your assistant history. \
             Other agents' posts are authored channel context, not your own replies."
                .to_string(),
        );
        lines.join("\n")
    }
}

pub fn project(
    channel: &Channel,
    run: &ChannelRun,
    agent_id: &str,
    entries: &[ChannelEntry],
    request: &str,
    delegation: Option<&str>,
    memory: Vec<String>,
    workspace_path: &str,
    workspace_access: &str,
) -> AgentTurnContext {
    let relevant: Vec<ChannelEntry> = if delegation.is_some() {
        entries
            .iter()
            .filter(|entry| {
                entry.author == agent_id
                    || entry.run_id.as_deref() == Some(run.id.as_str())
                    || entry.entry_type == ChannelEntryType::UserPost
            })
            .cloned()
            .collect()
    } else {
        entries.to_vec()
    };
    let timeline = relevant
        .into_iter()
        .rev()
        .take(RECENT_ENTRY_LIMIT)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    AgentTurnContext {
        agent_id: agent_id.to_string(),
        channel: ChannelContext {
            id: channel.id.clone(),
            title: channel.display_title(),
            instructions: channel.instructions.clone(),
            members: channel
                .members
                .iter()
                .map(|member| member.agent_id.clone())
                .collect(),
            current_lead: run.lead_agent_id.clone(),
        },
        run: RunContext {
            id: run.id.clone(),
            status: run.status.as_str().to_string(),
            goal: run.goal.clone(),
            messages_remaining: run.max_messages.saturating_sub(run.messages_used),
            turns_remaining: run.max_turns.saturating_sub(run.turns_used),
        },
        request: request.to_string(),
        delegation: delegation.map(str::to_string),
        timeline,
        summary: String::new(),
        artifacts: artifacts_from(entries),
        memory,
        workspace_path: workspace_path.to_string(),
        workspace_access: workspace_access.to_string(),
    }
}

fn artifacts_from(entries: &[ChannelEntry]) -> Vec<String> {
    let mut artifacts = Vec::new();
    for entry in entries {
        if let Some(list) = entry
            .payload
            .get("artifacts")
            .and_then(|value| value.as_array())
        {
            for item in list {
                if let Some(path) = item.as_str()
                    && !artifacts.iter().any(|existing| existing == path)
                {
                    artifacts.push(path.to_string());
                }
            }
        }
    }
    artifacts
}

fn render_entry(entry: &ChannelEntry) -> Option<String> {
    let text = entry.text();
    if text.trim().is_empty() && entry.entry_type != ChannelEntryType::MembershipEvent {
        return None;
    }
    match entry.entry_type {
        ChannelEntryType::UserPost => Some(format!("User:\n{text}")),
        ChannelEntryType::AgentPost => Some(format!("Agent {}:\n{text}", entry.author)),
        ChannelEntryType::DelegationCard => {
            let from = entry
                .payload
                .get("from_agent_id")
                .and_then(|value| value.as_str())
                .unwrap_or(&entry.author);
            let to = entry
                .payload
                .get("to_agent_id")
                .and_then(|value| value.as_str())
                .unwrap_or("member");
            Some(format!("Delegation {from} → {to}:\n{text}"))
        }
        ChannelEntryType::MembershipEvent => Some(format!("Channel event: {text}")),
        ChannelEntryType::ApprovalRequest
        | ChannelEntryType::InputRequest
        | ChannelEntryType::RunStatus => None,
    }
}
