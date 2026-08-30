use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use super::Channel;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelRunMode {
    Discussion,
    SequentialReview,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakerPlan {
    pub agent_ids: Vec<String>,
    pub optional_reply: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTurnAssignment {
    pub agent_id: String,
    pub objective: String,
    pub depends_on: Vec<String>,
    pub referenced_artifacts: Vec<String>,
}

const REVIEWER_OBJECTIVE: &str = "\
You are reviewing prior work in this shared channel workspace. \
Do not redo the user's original task from scratch.

Before responding:
1. Read prior agents' posts.
2. Inspect the files already created or modified in the shared workspace.
3. Run the relevant script or tests and verify the actual output.
4. Report correctness problems, inconsistencies, and concrete fixes \
(file, location, how to reproduce, suggested fix).
5. If the previous implementation is correct and you have nothing meaningful \
to add, reply exactly NO_REPLY.

Never invent command output. Do not provide another tutorial or alternative \
implementation unless it fixes a specific issue you found.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriorSpeaker {
    pub agent_id: String,
    pub name: String,
    pub status: String,
}

/// `@all` in a user post addresses every current member and requires a reply.
pub fn text_addresses_all(text: &str) -> bool {
    text.split_whitespace().any(|token| {
        let trimmed = token.trim_matches(|c: char| {
            matches!(
                c,
                '.' | ',' | '!' | '?' | ':' | ';' | '，' | '。' | '！' | '？'
            )
        });
        trimmed.eq_ignore_ascii_case("@all")
    })
}

/// Who should take a turn after a human post, and whether silence is allowed.
///
/// Unaddressed Team messages give every member a chance to speak.
/// `@` mentions those agents only. `@all` is expanded by the room before this
/// runs, so the mentioned set is every member and a reply is required.
/// Direct (one member) is always required.
pub fn speaker_plan(channel: &Channel, mentioned_agent_ids: &[String]) -> Result<SpeakerPlan> {
    if mentioned_agent_ids.is_empty() {
        let mut agent_ids = Vec::new();
        if channel.member(&channel.lead_agent_id).is_some() {
            agent_ids.push(channel.lead_agent_id.clone());
        }
        for member in &channel.members {
            if !agent_ids.iter().any(|id| id == &member.agent_id) {
                agent_ids.push(member.agent_id.clone());
            }
        }
        if agent_ids.is_empty() {
            bail!("a channel needs at least one agent");
        }
        return Ok(SpeakerPlan {
            optional_reply: agent_ids.len() > 1,
            agent_ids,
        });
    }

    let mut agent_ids = Vec::new();
    for agent_id in mentioned_agent_ids {
        if channel.member(agent_id).is_none() {
            bail!("agent '{agent_id}' is not a member of this channel");
        }
        if !agent_ids.iter().any(|existing| existing == agent_id) {
            agent_ids.push(agent_id.clone());
        }
    }
    Ok(SpeakerPlan {
        agent_ids,
        optional_reply: false,
    })
}

/// Models may wrap `NO_REPLY` in fences or extra whitespace when staying silent.
pub fn is_silent_reply(output: &str) -> bool {
    let trimmed = strip_wrapping_fences(output.trim());
    matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "no_reply" | "noreply" | "no reply" | "pass"
    )
}

fn strip_wrapping_fences(text: &str) -> String {
    let mut inner = text.trim().to_string();
    if inner.starts_with("```") {
        inner = inner.trim_start_matches('`').to_string();
        if let Some(rest) = inner.strip_prefix("json") {
            inner = rest.to_string();
        } else if let Some(rest) = inner.strip_prefix("text") {
            inner = rest.to_string();
        }
        inner = inner.trim().to_string();
        if let Some(stripped) = inner.strip_suffix("```") {
            inner = stripped.trim().to_string();
        }
    }
    inner
}

pub fn group_room_orchestration(
    channel_title: &str,
    speaker_name: &str,
    member_names: &[String],
    optional_reply: bool,
) -> String {
    group_room_orchestration_with_prior(
        channel_title,
        speaker_name,
        member_names,
        optional_reply,
        &[],
    )
}

pub fn group_room_orchestration_with_prior(
    channel_title: &str,
    speaker_name: &str,
    member_names: &[String],
    optional_reply: bool,
    prior: &[PriorSpeaker],
) -> String {
    let members = if member_names.is_empty() {
        speaker_name.to_string()
    } else {
        member_names.join(", ")
    };
    let prior_line = if prior.is_empty() {
        String::new()
    } else {
        let listed = prior
            .iter()
            .map(|speaker| format!("{} ({})", speaker.name, speaker.status))
            .collect::<Vec<_>>()
            .join(", ");
        format!("Already in this round: {listed}.\n")
    };
    if optional_reply {
        format!(
            "You are {speaker_name} in the group channel \"{channel_title}\". \
             People here: {members}, plus the human.\n\
             {prior_line}\
             The human spoke to the room, not to you specifically.\n\
             Reply only if you have something useful to add that earlier speakers did not cover, \
             in your own voice, as a person in a group conversation.\n\
             If you would stay silent, reply with exactly NO_REPLY and nothing else."
        )
    } else {
        format!(
            "You are {speaker_name} in channel \"{channel_title}\". Members: {members}.\n\
             {prior_line}\
             Reply in your own voice, as a person in this conversation. \
             If you were named with @, the human is talking to you."
        )
    }
}

/// Channel instructions can force a mode. Otherwise unaddressed Team turns
/// run as sequential review (lead implements, later members verify).
/// `@` / `@all` stay discussion. Direct Channels stay discussion.
pub fn resolve_run_mode(channel: &Channel, plan: &SpeakerPlan) -> ChannelRunMode {
    if let Some(mode) = parse_instructions_mode(&channel.instructions) {
        return mode;
    }
    if plan.optional_reply && plan.agent_ids.len() > 1 {
        ChannelRunMode::SequentialReview
    } else {
        ChannelRunMode::Discussion
    }
}

fn parse_instructions_mode(instructions: &str) -> Option<ChannelRunMode> {
    let lower = instructions.to_ascii_lowercase();
    if lower.contains("sequential review")
        || lower.contains("pipeline")
        || lower.contains("协作流水线")
    {
        Some(ChannelRunMode::SequentialReview)
    } else if lower.contains("discussion") || lower.contains("群聊") {
        Some(ChannelRunMode::Discussion)
    } else {
        None
    }
}

pub fn speaker_assignment(
    mode: ChannelRunMode,
    speaker_id: &str,
    speaker_index: usize,
    request: &str,
    prior: &[PriorSpeaker],
    artifacts: &[String],
) -> AgentTurnAssignment {
    let depends_on = prior
        .iter()
        .map(|speaker| speaker.agent_id.clone())
        .collect();
    let referenced_artifacts = artifacts.to_vec();
    let objective = match mode {
        ChannelRunMode::Discussion => request.to_string(),
        ChannelRunMode::SequentialReview if speaker_index == 0 => format!(
            "Implement the user's request in the shared workspace.\n\nUser request:\n{request}"
        ),
        ChannelRunMode::SequentialReview => {
            let prior_names = prior
                .iter()
                .map(|speaker| speaker.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let artifact_line = if artifacts.is_empty() {
                "No structured artifacts were attached; inspect the shared workspace.".to_string()
            } else {
                format!("Referenced artifacts: {}.", artifacts.join(", "))
            };
            format!(
                "{REVIEWER_OBJECTIVE}\n\nUser request (for context only, do not redo it):\n{request}\n\
                 Prior speakers this round: {prior_names}.\n{artifact_line}"
            )
        }
    };
    AgentTurnAssignment {
        agent_id: speaker_id.to_string(),
        objective,
        depends_on,
        referenced_artifacts,
    }
}

pub fn sequential_review_orchestration(
    speaker_name: &str,
    speaker_index: usize,
    optional_reply: bool,
    prior: &[PriorSpeaker],
    artifacts: &[String],
) -> String {
    if speaker_index == 0 {
        return format!(
            "You are {speaker_name}, the implementer for this sequential-review channel turn. \
             Complete the user's request in the shared workspace. Create or modify files and run them. \
             Later members will verify your work."
        );
    }
    let prior_line = if prior.is_empty() {
        String::new()
    } else {
        let listed = prior
            .iter()
            .map(|speaker| format!("{} ({})", speaker.name, speaker.status))
            .collect::<Vec<_>>()
            .join(", ");
        format!("Already in this round: {listed}.\n")
    };
    let artifact_line = if artifacts.is_empty() {
        String::new()
    } else {
        format!("Referenced artifacts: {}.\n", artifacts.join(", "))
    };
    let silence = if optional_reply {
        "If the previous work is correct and you have nothing to add, reply exactly NO_REPLY."
    } else {
        "You were asked to review; report verification results even if everything looks correct."
    };
    format!(
        "You are {speaker_name}, the reviewer for this sequential-review channel turn.\n\
         {prior_line}{artifact_line}\
         Inspect prior posts and workspace files. Run the implementation. \
         Report only concrete issues. Do not redo the original task.\n\
         Never invent command output.\n\
         {silence}"
    )
}
