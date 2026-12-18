//! Channel context projection with KV-Cache preservation.
//!
//! Splits projected context cleanly into:
//! - `trusted_system_context` — **STATIC** per-channel & per-speaker prefix
//!   (agent display name, channel title, member roster with names & descriptions,
//!   channel instructions, workspace path). Never contains per-turn counters,
//!   prior speakers, or dynamic artifacts so provider KV-caches stay warm.
//! - `trailing_turn_context` — **DYNAMIC** per-turn context appended alongside
//!   the turn's user input (run goal, budgets, shared RoomBoard, rolling channel
//!   summary, referenced artifacts, recalled AgentMemory, and live user steering).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use crate::types::Message;

use super::coordinate::MemberProfile;
use super::{Channel, ChannelEntry, ChannelEntryType, ChannelRun, RECENT_ENTRY_LIMIT, RoomBoard};

const ROLLING_SUMMARY_MAX_LINES: usize = 16;
const ROLLING_SUMMARY_LINE_CHARS: usize = 140;
/// Soft character budget for raw timeline entries kept verbatim in a channel
/// speaker's prompt history (~6k tokens). Entries exceeding this budget roll
/// into the deterministic `summary` block rather than flooding the context.
const RECENT_TIMELINE_MAX_CHARS: usize = 24_000;
const MIN_RECENT_TIMELINE_ENTRIES: usize = 2;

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
    /// Map of `agent_id -> display_name` so prompts show human-readable names instead of UUIDs.
    #[serde(default)]
    pub member_names: HashMap<String, String>,
    /// Rich roster lines (`- @Name: description`) for static system identity.
    #[serde(default)]
    pub member_roster: Vec<String>,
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
    #[serde(default)]
    pub board: RoomBoard,
    #[serde(default)]
    pub user_interjections: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ProjectedTurnInput {
    /// Runtime-owned static Channel identity. Merged into the agent system
    /// prompt — never passed through `Subagent::with_history()`.
    /// Kept byte-for-byte invariant across turns in a channel for KV-Cache hits.
    pub trusted_system_context: String,
    /// Dynamic per-turn context (run goal, shared RoomBoard, rolling summary,
    /// artifacts, recalled memory, user interjections). Appended to the trailing
    /// turn input rather than mutating the cached system prefix.
    pub trailing_turn_context: String,
    pub history: Vec<Message>,
    pub artifacts: Vec<String>,
    pub workspace_path: String,
}

impl AgentTurnContext {
    pub fn to_projected_input(&self) -> ProjectedTurnInput {
        ProjectedTurnInput {
            trusted_system_context: self.system_block(),
            trailing_turn_context: self.trailing_context_block(),
            history: self.history_messages(),
            artifacts: self.artifacts.clone(),
            workspace_path: self.workspace_path.clone(),
        }
    }

    /// History only. Trusted Channel identity lives in `system_block()`.
    pub fn to_messages(&self) -> Vec<Message> {
        self.history_messages()
    }

    fn display_name<'a>(&'a self, agent_id: &'a str) -> &'a str {
        self.channel
            .member_names
            .get(agent_id)
            .map(String::as_str)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(agent_id)
    }

    fn history_messages(&self) -> Vec<Message> {
        let skip_request = self.timeline.iter().rposition(|entry| {
            entry.entry_type == ChannelEntryType::UserPost && entry.text() == self.request
        });
        let mut messages: Vec<Message> = Vec::new();
        let push_user_block = |msgs: &mut Vec<Message>, block: String| {
            // Coalesce consecutive non-self channel entries into a single
            // `Role::User` turn so strict alternating-role providers never see
            // runs of consecutive `role: "user"` messages.
            if let Some(last) = msgs.last_mut()
                && last.role == crate::types::Role::User
                && last.images.is_none()
            {
                match last.content.as_mut() {
                    Some(existing) if !existing.is_empty() => {
                        existing.push_str("\n\n---\n\n");
                        existing.push_str(&block);
                        return;
                    }
                    _ => {}
                }
            }
            msgs.push(Message::user(&block));
        };
        for (index, entry) in self.timeline.iter().enumerate() {
            if skip_request == Some(index) {
                // The runner still appends `request` as the current user turn.
                continue;
            }
            if entry.entry_type == ChannelEntryType::AgentPost && entry.author == self.agent_id {
                messages.push(Message::assistant(&entry.text()));
            } else if let Some(block) = render_entry(entry, &self.channel.member_names) {
                push_user_block(&mut messages, block);
            }
        }
        if let Some(delegation) = &self.delegation {
            let lead_name = self.display_name(&self.channel.current_lead);
            push_user_block(
                &mut messages,
                format!("Delegation from {lead_name}:\n{delegation}"),
            );
        }
        messages
    }

    /// **Static** per-channel system context — safe for provider KV-Cache prefix pinning.
    /// Does NOT include per-turn volatile counters, run status, prior speakers, or artifacts.
    pub fn system_block(&self) -> String {
        let is_direct = self.channel.members.len() <= 1;
        let mut lines = Vec::new();
        if is_direct {
            lines.push("You are in a direct 1:1 conversation with the human user.".to_string());
        } else {
            let self_name = self.display_name(&self.agent_id);
            let lead_name = self.display_name(&self.channel.current_lead);
            lines.push(format!(
                "You are @{} (id={}) in channel \"{}\".",
                self_name.replace(' ', "_"),
                self.agent_id,
                self.channel.title
            ));
            if !self.channel.member_roster.is_empty() {
                lines.push(format!(
                    "Channel members:\n{}",
                    self.channel.member_roster.join("\n")
                ));
            } else {
                let formatted_members: Vec<String> = self
                    .channel
                    .members
                    .iter()
                    .map(|id| format!("@{}", self.display_name(id).replace(' ', "_")))
                    .collect();
                lines.push(format!(
                    "Channel members: {}.",
                    formatted_members.join(", ")
                ));
            }
            lines.push(format!("Current lead: @{}.", lead_name.replace(' ', "_")));
        }
        if !self.channel.instructions.trim().is_empty() {
            lines.push(format!(
                "Channel instructions:\n{}",
                self.channel.instructions
            ));
        }
        if !self.workspace_path.is_empty() {
            lines.push(format!(
                "Workspace: {} ({})",
                self.workspace_path, self.workspace_access
            ));
        }
        if !is_direct {
            lines.push(
                "Only your own previous posts in this channel are your assistant history. \
                 Other agents' posts are authored channel context, not your own replies."
                    .to_string(),
            );
        }
        lines.join("\n")
    }

    /// **Dynamic** per-turn trailing context injected alongside the current turn's user input.
    /// Keeping volatile run state out of `system_block()` preserves provider KV-Cache hits.
    pub fn trailing_context_block(&self) -> String {
        let is_direct = self.channel.members.len() <= 1;
        let mut sections = Vec::new();
        if !is_direct {
            if !self.run.goal.trim().is_empty() {
                sections.push(format!("Current run goal: {}", self.run.goal));
            }
            sections.push(format!(
                "Run status: {}. Budgets remaining: {} messages, {} turns.",
                self.run.status, self.run.messages_remaining, self.run.turns_remaining
            ));
        }
        if !self.board.is_empty() {
            sections.push(format!(
                "Shared Room Board:\n{}",
                self.board.render_markdown()
            ));
        }
        if !self.summary.trim().is_empty() {
            sections.push(format!("Earlier channel summary:\n{}", self.summary));
        }
        if !self.artifacts.is_empty() {
            sections.push(format!(
                "Referenced workspace artifacts: {}.",
                self.artifacts.join(", ")
            ));
        }
        if !self.memory.is_empty() {
            sections.push(format!(
                "Your persona memory:\n- {}",
                self.memory.join("\n- ")
            ));
        }
        if !self.user_interjections.is_empty() {
            sections.push(format!(
                "New human messages posted while this run was active (prioritize these):\n- {}",
                self.user_interjections.join("\n- ")
            ));
        }
        sections.join("\n\n")
    }
}

#[allow(clippy::too_many_arguments)]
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
    let profiles = MemberProfile::from_channel(channel);
    project_enriched(
        channel,
        run,
        agent_id,
        entries,
        request,
        delegation,
        memory,
        workspace_path,
        workspace_access,
        &profiles,
        RoomBoard::default(),
        Vec::new(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn project_enriched(
    channel: &Channel,
    run: &ChannelRun,
    agent_id: &str,
    entries: &[ChannelEntry],
    request: &str,
    delegation: Option<&str>,
    memory: Vec<String>,
    workspace_path: &str,
    workspace_access: &str,
    profiles: &[MemberProfile],
    board: RoomBoard,
    user_interjections: Vec<String>,
) -> AgentTurnContext {
    let mut member_names = HashMap::new();
    let mut member_roster = Vec::new();
    for profile in profiles {
        member_names.insert(profile.agent_id.clone(), profile.name.clone());
        let handle = format!("@{}", profile.name.replace(' ', "_"));
        let role_tag = if profile.agent_id == run.lead_agent_id {
            "Lead"
        } else {
            "Member"
        };
        let desc = profile.description.trim();
        let prompt = profile.prompt.trim();
        let summary_source = if !desc.is_empty() && !desc.eq_ignore_ascii_case(profile.name.trim())
        {
            desc
        } else if !prompt.is_empty() {
            prompt
        } else {
            ""
        };
        let mut line = if !summary_source.is_empty() {
            format!(
                "- {handle} [{role_tag}]: {}",
                clip_single_line(summary_source, 200)
            )
        } else {
            format!("- {handle} [{role_tag}]")
        };
        if !profile.skills.is_empty() {
            line.push_str(&format!(" (skills: {})", profile.skills.join(", ")));
        }
        member_roster.push(line);
    }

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

    let count_split = relevant.len().saturating_sub(RECENT_ENTRY_LIMIT);
    // Also enforce a character budget on recent raw entries (while always
    // keeping at least `MIN_RECENT_TIMELINE_ENTRIES`) so huge multi-KB channel
    // posts automatically roll into `summary` instead of bloating speaker prompts.
    let mut budget_split = relevant.len();
    let mut kept_chars = 0usize;
    let mut kept_count = 0usize;
    for idx in (count_split..relevant.len()).rev() {
        let entry_chars = relevant[idx].text().len().saturating_add(48);
        if kept_count >= MIN_RECENT_TIMELINE_ENTRIES
            && kept_chars.saturating_add(entry_chars) > RECENT_TIMELINE_MAX_CHARS
        {
            break;
        }
        kept_chars = kept_chars.saturating_add(entry_chars);
        kept_count += 1;
        budget_split = idx;
    }
    let split_idx = count_split.max(budget_split);
    let summary = if split_idx > 0 {
        summarize_older_entries(&relevant[..split_idx], &member_names)
    } else {
        String::new()
    };
    let timeline = relevant.into_iter().skip(split_idx).collect();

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
            member_names,
            member_roster,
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
        summary,
        artifacts: artifacts_from(entries),
        memory,
        workspace_path: workspace_path.to_string(),
        workspace_access: workspace_access.to_string(),
        board,
        user_interjections,
    }
}

/// Deterministic, zero-cost rolling summary of older entries truncated beyond
/// `RECENT_ENTRY_LIMIT`, preserving speaker names, intent, and key outcomes.
fn summarize_older_entries(
    older: &[ChannelEntry],
    member_names: &HashMap<String, String>,
) -> String {
    let mut lines = Vec::new();
    let start = older.len().saturating_sub(ROLLING_SUMMARY_MAX_LINES);
    if start > 0 {
        lines.push(format!("({start} earlier entries omitted)"));
    }
    for entry in &older[start..] {
        let text = clip_single_line(&entry.text(), ROLLING_SUMMARY_LINE_CHARS);
        if text.is_empty() {
            continue;
        }
        match entry.entry_type {
            ChannelEntryType::UserPost => lines.push(format!("- Human: {text}")),
            ChannelEntryType::AgentPost => {
                let name = member_names
                    .get(&entry.author)
                    .map(String::as_str)
                    .unwrap_or(&entry.author);
                lines.push(format!("- {name}: {text}"));
            }
            ChannelEntryType::DelegationCard => {
                let from = entry
                    .payload
                    .get("from_agent_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&entry.author);
                let to = entry
                    .payload
                    .get("to_agent_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("member");
                let from_name = member_names.get(from).map(String::as_str).unwrap_or(from);
                let to_name = member_names.get(to).map(String::as_str).unwrap_or(to);
                lines.push(format!("- Handoff {from_name} → {to_name}: {text}"));
            }
            _ => {}
        }
    }
    lines.join("\n")
}

fn clip_single_line(text: &str, max_chars: usize) -> String {
    let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= max_chars {
        compact
    } else {
        let truncated: String = compact.chars().take(max_chars).collect();
        format!("{truncated}…")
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

fn render_entry(entry: &ChannelEntry, member_names: &HashMap<String, String>) -> Option<String> {
    let text = entry.text();
    if text.trim().is_empty() && entry.entry_type != ChannelEntryType::MembershipEvent {
        return None;
    }
    match entry.entry_type {
        ChannelEntryType::UserPost => Some(format!("User:\n{text}")),
        ChannelEntryType::AgentPost => {
            let display = member_names
                .get(&entry.author)
                .map(String::as_str)
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(&entry.author);
            Some(format!("Agent {display}:\n{text}"))
        }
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
            let from_name = member_names.get(from).map(String::as_str).unwrap_or(from);
            let to_name = member_names.get(to).map(String::as_str).unwrap_or(to);
            Some(format!("Delegation {from_name} → {to_name}:\n{text}"))
        }
        ChannelEntryType::MembershipEvent => Some(format!("Channel event: {text}")),
        ChannelEntryType::ApprovalRequest
        | ChannelEntryType::InputRequest
        | ChannelEntryType::RunStatus => None,
    }
}
