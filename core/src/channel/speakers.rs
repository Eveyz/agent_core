use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use super::Channel;
use super::coordinate::{CoordinationInput, IntentClassifier, MemberProfile, coordinate_with};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ChannelRunMode {
    Discussion,
    SingleOwner,
    #[default]
    WorkThenReview,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakerPlan {
    pub agent_ids: Vec<String>,
    pub optional_reply: bool,
    #[serde(default)]
    pub mode: ChannelRunMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTurnAssignment {
    pub agent_id: String,
    pub objective: String,
    pub depends_on: Vec<String>,
    pub referenced_artifacts: Vec<String>,
}

const IMPLEMENT_OBJECTIVE: &str = "\
Implement the user's request in the shared workspace.
Create or modify files, run them, and report what changed.
Do not wait for another agent to do the implementation.";

const REVIEW_OBJECTIVE: &str = "\
Review prior work in this shared channel workspace.
Do not redo the user's original task from scratch.
Inspect handed-off artifacts and the workspace, run the implementation,
and report only concrete issues.
If the previous work is correct and you have nothing to add, reply exactly NO_REPLY.
Never invent command output.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOutcome {
    Completed,
    Verified,
    ChangesRequested,
    Blocked,
    Silent,
}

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
/// Unaddressed Team messages pick a collaboration mode: work-then-review when a
/// reviewer is present, otherwise a single owner. `@` mentions those agents
/// only. `@all` is expanded by the room before this runs, so the mentioned set
/// is every member and a reply is required. Direct (one member) is always
/// required.
pub fn speaker_plan(channel: &Channel, mentioned_agent_ids: &[String]) -> Result<SpeakerPlan> {
    speaker_plan_with(
        channel,
        mentioned_agent_ids,
        "",
        &MemberProfile::from_channel(channel),
    )
}

pub fn speaker_plan_with(
    channel: &Channel,
    mentioned_agent_ids: &[String],
    user_text: &str,
    members: &[MemberProfile],
) -> Result<SpeakerPlan> {
    speaker_plan_classified(channel, mentioned_agent_ids, user_text, members, None)
}

pub fn speaker_plan_classified(
    channel: &Channel,
    mentioned_agent_ids: &[String],
    user_text: &str,
    members: &[MemberProfile],
    classifier: Option<&dyn IntentClassifier>,
) -> Result<SpeakerPlan> {
    for agent_id in mentioned_agent_ids {
        if channel.member(agent_id).is_none() {
            bail!("agent '{agent_id}' is not a member of this channel");
        }
    }
    if channel.members.is_empty() {
        bail!("a channel needs at least one agent");
    }
    Ok(coordinate_with(
        CoordinationInput {
            channel,
            user_text,
            mentioned_agent_ids,
            members,
        },
        classifier,
    )
    .plan)
}

/// Models may wrap `NO_REPLY` in fences or extra whitespace when staying silent.
pub fn is_silent_reply(output: &str) -> bool {
    matches!(parse_turn_outcome(output), TurnOutcome::Silent)
}

pub fn parse_turn_outcome(output: &str) -> TurnOutcome {
    let trimmed = strip_wrapping_fences(output.trim());
    let last = last_nonempty_line(&trimmed);
    match normalize_outcome_token(last).as_str() {
        "NO_REPLY" | "NOREPLY" | "PASS" => TurnOutcome::Silent,
        "VERIFIED" => TurnOutcome::Verified,
        "CHANGES_REQUESTED" => TurnOutcome::ChangesRequested,
        "BLOCKED" => TurnOutcome::Blocked,
        "COMPLETED" => TurnOutcome::Completed,
        _ => {
            let lower = trimmed.to_ascii_lowercase();
            if matches!(lower.as_str(), "no_reply" | "noreply" | "no reply" | "pass") {
                TurnOutcome::Silent
            } else {
                TurnOutcome::Completed
            }
        }
    }
}

fn last_nonempty_line(text: &str) -> &str {
    text.lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
}

fn normalize_outcome_token(line: &str) -> String {
    line.trim_matches(|c: char| matches!(c, '.' | '!' | '*' | '`'))
        .to_ascii_uppercase()
        .replace(' ', "_")
}

fn is_outcome_token(line: &str) -> bool {
    matches!(
        normalize_outcome_token(line).as_str(),
        "NO_REPLY"
            | "NOREPLY"
            | "PASS"
            | "VERIFIED"
            | "CHANGES_REQUESTED"
            | "BLOCKED"
            | "COMPLETED"
    )
}

/// Body of a speaker turn with the trailing outcome token removed.
/// Empty when the model only returned a silence/verified token.
pub fn visible_turn_text(output: &str) -> Option<String> {
    let trimmed = strip_wrapping_fences(output.trim());
    let mut lines: Vec<&str> = trimmed.lines().collect();
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    if lines
        .last()
        .is_some_and(|line| is_outcome_token(line.trim()))
    {
        lines.pop();
    }
    let body = lines.join("\n").trim().to_string();
    if body.is_empty() { None } else { Some(body) }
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

/// Prefer the mode stored on the plan. Channel instructions were already
/// applied when the plan was written.
pub fn resolve_run_mode(_channel: &Channel, plan: &SpeakerPlan) -> ChannelRunMode {
    plan.mode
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
        ChannelRunMode::Discussion | ChannelRunMode::SingleOwner => request.to_string(),
        ChannelRunMode::WorkThenReview if speaker_index == 0 => {
            format!("{IMPLEMENT_OBJECTIVE}\n\nUser request:\n{request}")
        }
        ChannelRunMode::WorkThenReview => {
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
                "{REVIEW_OBJECTIVE}\n\nUser request (for context only, do not redo it):\n{request}\n\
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
            "You are {speaker_name}, the implementer for this work-then-review turn. \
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
        "You are {speaker_name}, the reviewer for this work-then-review turn.\n\
         {prior_line}{artifact_line}\
         Inspect prior posts and workspace files. Run the implementation. \
         Report only concrete issues. Do not redo the original task.\n\
         Never invent command output.\n\
         {silence}"
    )
}
