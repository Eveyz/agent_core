use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use super::Channel;
use super::coordinate::{
    CoordinationInput, IntentClassifier, MemberProfile, coordinate_with_history,
};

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
    #[serde(default)]
    pub rounds_completed: u32,
    #[serde(default)]
    pub wave_start_ordinal: i64,
}

impl Default for SpeakerPlan {
    fn default() -> Self {
        Self {
            agent_ids: Vec::new(),
            optional_reply: false,
            mode: ChannelRunMode::WorkThenReview,
            rounds_completed: 0,
            wave_start_ordinal: 0,
        }
    }
}

/// Single bounded wave per user message — control always returns to the human
/// instead of snowballing into unsolicited follow-up rounds.
pub const DISCUSSION_MAX_ROUNDS: u32 = 1;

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
/// Unaddressed Team messages pick a collaboration mode: discussion invites the
/// whole room and members may pass; work-then-review when a reviewer is present
/// and the classifier / instructions did not choose discussion. `@` mentions
/// those agents only and they may pass. `@all` is expanded by the room before
/// this runs, so the mentioned set is every member and a reply is required.
/// Direct (one member) is always required.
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
    speaker_plan_classified_with_history(
        channel,
        mentioned_agent_ids,
        user_text,
        members,
        classifier,
        &[],
    )
}

pub fn speaker_plan_classified_with_history(
    channel: &Channel,
    mentioned_agent_ids: &[String],
    user_text: &str,
    members: &[MemberProfile],
    classifier: Option<&dyn IntentClassifier>,
    recent_history: &[(String, String)],
) -> Result<SpeakerPlan> {
    for agent_id in mentioned_agent_ids {
        if channel.member(agent_id).is_none() {
            bail!("agent '{agent_id}' is not a member of this channel");
        }
    }
    if channel.members.is_empty() {
        bail!("a channel needs at least one agent");
    }
    Ok(coordinate_with_history(
        CoordinationInput {
            channel,
            user_text,
            mentioned_agent_ids,
            members,
        },
        classifier,
        recent_history,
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
        "NO_REPLY" | "NOREPLY" | "NO_RESPONSE" | "NORESPONSE" | "PASS" | "(PASS)" => {
            TurnOutcome::Silent
        }
        "VERIFIED" => TurnOutcome::Verified,
        "CHANGES_REQUESTED" => TurnOutcome::ChangesRequested,
        "BLOCKED" => TurnOutcome::Blocked,
        "COMPLETED" => TurnOutcome::Completed,
        _ => {
            let lower = trimmed.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "no_reply" | "noreply" | "no reply" | "no_response" | "no response" | "pass"
            ) {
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
    line.trim_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '.' | '!' | '*' | '`' | '_' | ':' | '#' | '(' | ')' | '~'
            )
    })
    .trim()
    .to_ascii_uppercase()
    .replace([' ', '-'], "_")
}

fn is_outcome_token(line: &str) -> bool {
    matches!(
        normalize_outcome_token(line).as_str(),
        "NO_REPLY"
            | "NOREPLY"
            | "NO_RESPONSE"
            | "NORESPONSE"
            | "PASS"
            | "(PASS)"
            | "VERIFIED"
            | "CHANGES_REQUESTED"
            | "BLOCKED"
            | "COMPLETED"
    )
}

/// Body of a speaker turn with machine outcome tokens removed.
/// Empty when the model only returned a silence/verified token.
pub fn visible_turn_text(output: &str) -> Option<String> {
    let trimmed = strip_wrapping_fences(output.trim());
    let body = trimmed
        .lines()
        .filter(|line| !is_outcome_token(line.trim()))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    if body.is_empty() { None } else { Some(body) }
}

pub fn strip_outcome_from_messages(messages: &mut [crate::types::Message]) {
    use crate::types::Role;
    for message in messages.iter_mut() {
        if message.role != Role::Assistant {
            continue;
        }
        if let Some(content) = message.content.as_mut() {
            *content = visible_turn_text(content).unwrap_or_default();
        }
    }
}

/// `@Name` / `@id` tokens in speaker text that address current members.
pub fn mentioned_member_ids(text: &str, members: &[MemberProfile]) -> Vec<String> {
    let mut ids = Vec::new();
    for token in mention_tokens(text) {
        if token.eq_ignore_ascii_case("all") {
            for member in members {
                if !ids.iter().any(|id| id == &member.agent_id) {
                    ids.push(member.agent_id.clone());
                }
            }
            continue;
        }
        if let Some(member) = members.iter().find(|member| mention_matches(token, member)) {
            if !ids.iter().any(|id| id == &member.agent_id) {
                ids.push(member.agent_id.clone());
            }
        }
    }
    ids
}

/// Invite set for the current room wave: everyone, or the @-named subset
/// collected from the last human post onward (including later agent posts).
pub fn resolve_responders(
    members: &[MemberProfile],
    texts_since_last_user: &[String],
) -> Vec<String> {
    let mut everyone = false;
    let mut mentioned = Vec::new();
    for text in texts_since_last_user {
        if text_addresses_all(text) {
            everyone = true;
        }
        for id in mentioned_member_ids(text, members) {
            if !mentioned.iter().any(|existing| existing == &id) {
                mentioned.push(id);
            }
        }
    }
    if everyone || mentioned.is_empty() {
        members
            .iter()
            .map(|member| member.agent_id.clone())
            .collect()
    } else {
        members
            .iter()
            .filter(|member| mentioned.iter().any(|id| id == &member.agent_id))
            .map(|member| member.agent_id.clone())
            .collect()
    }
}

pub fn order_round_speakers(ids: &[String], round: u32) -> Vec<String> {
    if ids.is_empty() {
        return Vec::new();
    }
    let offset = (round as usize) % ids.len();
    let mut ordered = ids[offset..].to_vec();
    ordered.extend_from_slice(&ids[..offset]);
    ordered
}

fn mention_tokens(text: &str) -> impl Iterator<Item = &str> {
    text.split_whitespace().filter_map(|token| {
        let trimmed = token.trim_matches(|c: char| {
            matches!(
                c,
                '.' | ',' | '!' | '?' | ':' | ';' | '，' | '。' | '！' | '？' | '"' | '\''
            )
        });
        trimmed.strip_prefix('@').filter(|name| !name.is_empty())
    })
}

fn mention_matches(token: &str, member: &MemberProfile) -> bool {
    let token = token.replace(' ', "_");
    let name = member.name.replace(' ', "_");
    token.eq_ignore_ascii_case(&name) || token.eq_ignore_ascii_case(&member.agent_id)
}

fn at_member_list(names: &[String]) -> String {
    names
        .iter()
        .map(|name| format!("@{}", name.replace(' ', "_")))
        .collect::<Vec<_>>()
        .join(", ")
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
        format!("@{speaker_name}")
    } else {
        at_member_list(member_names)
    };
    let prior_line = if prior.is_empty() {
        String::new()
    } else {
        let listed = prior
            .iter()
            .map(|speaker| format!("@{} ({})", speaker.name.replace(' ', "_"), speaker.status))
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
             To ask or hand work to a teammate, write @TheirName exactly as listed; they will get a turn.\n\
             If you would stay silent, reply with exactly (pass) and nothing else."
        )
    } else {
        format!(
            "You are {speaker_name} in channel \"{channel_title}\". Members: {members}.\n\
             {prior_line}\
             Reply in your own voice, as a person in this conversation. \
             If you were named with @, that person is talking to you.\n\
             To ask or hand work to a teammate, write @TheirName exactly as listed; they will get a turn."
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

/// **KV-Cache-safe static** role orchestration for `system_prompt` — contains NO
/// per-turn changing lists like `prior` speakers or dynamic artifacts.
pub fn static_channel_orchestration(
    mode: ChannelRunMode,
    channel_title: &str,
    speaker_name: &str,
    speaker_index: usize,
    member_names: &[String],
    optional_reply: bool,
) -> String {
    let members = if member_names.is_empty() {
        format!("@{}", speaker_name.replace(' ', "_"))
    } else {
        at_member_list(member_names)
    };
    match mode {
        ChannelRunMode::WorkThenReview if speaker_index == 0 => format!(
            "You are {speaker_name}, the implementer in channel \"{channel_title}\".\n\
             Members: {members}.\n\
             Complete the user's request in the shared workspace. Create or modify files and verify them.\n\
             Use `handoff_to(target_agent, task, artifacts)` to hand follow-up work or review to a teammate, \
             and `update_room_board` to share key decisions or artifacts."
        ),
        ChannelRunMode::WorkThenReview => {
            let silence = if optional_reply {
                "If previous work is correct and you have nothing concrete to add, call `pass_turn`."
            } else {
                "You were asked to review; report concrete verification results even if everything looks correct."
            };
            format!(
                "You are {speaker_name}, a reviewer in channel \"{channel_title}\".\n\
                 Members: {members}.\n\
                 Inspect prior posts, the Room Board, and workspace files. Run the implementation and report only concrete issues. \
                 Do not redo the original task from scratch.\n\
                 Use `handoff_to(target_agent, task, artifacts)` if someone else needs to act.\n\
                 Never invent command output.\n\
                 {silence}"
            )
        }
        ChannelRunMode::Discussion => {
            let guidance = if optional_reply {
                "Give one focused contribution if you have something useful to add that earlier speakers did not cover. \
                 Otherwise call `pass_turn` (or reply `(pass)` if tools are unavailable)."
            } else {
                "Give one focused contribution in your own voice from your role's perspective. \
                 After this wave completes, control returns directly to the human."
            };
            format!(
                "{}\n\nYou are {speaker_name} in group channel \"{channel_title}\". People here: {members}, plus the human.\n\
                 {guidance}\n\
                 Plain-text `@Name` mentions do NOT summon teammates; only call `handoff_to(target_agent, task, artifacts)` if explicit follow-up work is needed, \
                 and use `update_room_board` to record shared decisions or findings.",
                super::coordinate::ROOM_TALK_CONTRACT
            )
        }
        ChannelRunMode::SingleOwner if member_names.len() > 1 => format!(
            "You are {speaker_name}, coordinating this turn in channel \"{channel_title}\". Members: {members}.\n\
             - Check each teammate's capability card under `Channel members` before deciding whether to handle the request yourself or delegate.\n\
             - If you can answer or complete the user's request cleanly yourself, do so concisely — the turn ends immediately after you.\n\
             - If specialized teammate work is genuinely needed, call `handoff_to(target_agent, task, artifacts)` with a self-contained brief (include concrete inputs like URLs/ASINs/IDs, key upstream findings, and workspace file paths so the teammate can start immediately). Keep your own reply brief and let the specialist deliver their detailed work. \
             Writing `@TheirName` in text is only a mention and does NOT summon them.\n\
             - Do not over-delegate simple questions or bounce tasks in loops. Use `update_room_board` to track shared decisions or artifacts."
        ),
        ChannelRunMode::SingleOwner => format!(
            "You are {speaker_name}. Reply naturally in your own voice and complete the user's request concisely."
        ),
    }
}

/// Format dynamic per-turn round progress (`Already in this round: ...`) for
/// injection into the **trailing user turn**, keeping `system_prompt` KV-cache warm.
pub fn dynamic_round_brief(prior: &[PriorSpeaker]) -> String {
    if prior.is_empty() {
        return String::new();
    }
    let listed = prior
        .iter()
        .map(|speaker| format!("@{} ({})", speaker.name.replace(' ', "_"), speaker.status))
        .collect::<Vec<_>>()
        .join(", ");
    format!("Already spoke in this round: {listed}.")
}

pub fn sequential_review_orchestration(
    speaker_name: &str,
    speaker_index: usize,
    optional_reply: bool,
    prior: &[PriorSpeaker],
    artifacts: &[String],
    member_names: &[String],
) -> String {
    let members_line = if member_names.is_empty() {
        String::new()
    } else {
        format!("Members: {}.\n", at_member_list(member_names))
    };
    if speaker_index == 0 {
        return format!(
            "You are {speaker_name}, the implementer for this work-then-review turn. \
             Complete the user's request in the shared workspace. Create or modify files and run them. \
             Later members will verify your work.\n\
             {members_line}\
             To ask a teammate to take a turn, write @TheirName exactly as listed; they will get a turn."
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
         {prior_line}{artifact_line}{members_line}\
         Inspect prior posts and workspace files. Run the implementation. \
         Report only concrete issues. Do not redo the original task.\n\
         To ask a teammate to take a turn, write @TheirName exactly as listed; they will get a turn.\n\
         Never invent command output.\n\
         {silence}"
    )
}
