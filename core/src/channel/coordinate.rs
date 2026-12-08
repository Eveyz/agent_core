//! Invisible Channel coordinator: pick a collaboration mode, assign turns,
//! and decide what happens after a speaker finishes.
//!
//! This is not a speaking agent. Hard rules (`@`, Direct, channel instructions)
//! win. Unaddressed Team messages go through a bounded intent classifier;
//! if that fails, fall back to role-based work-then-review.

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;

use crate::client::OpenAIClient;
use crate::types::Message;

use super::Channel;
use super::speakers::{ChannelRunMode, SpeakerPlan};

const CLASSIFY_TIMEOUT: Duration = Duration::from_secs(15);
const CLASSIFY_MAX_TOKENS: u32 = 256;
const MAX_DESCRIPTION_CHARS: usize = 400;
const MAX_PROMPT_CHARS: usize = 1200;

const COORDINATOR_SYSTEM: &str = "\
You are the invisible coordinator of a multi-agent channel.
You never speak to the human. You only choose who should take a turn.

Read each member's description, skills, and prompt. Route by what they are for, not by name.

Return JSON only:
{\"mode\":\"discussion\"|\"single_owner\"|\"work_then_review\",\"agent_ids\":[\"id\"],\"optional_reply\":true|false}

mode:
- discussion: the whole room is invited to the conversation (introductions, opinions, Q&A).
  Do not list a subset of speakers; the platform invites every current member.
  optional_reply=true unless the human asked everyone / those people to respond.
- work_then_review: one implementer first, then reviewers. Later speakers may be optional.
- single_owner: only one agent should act.

Rules:
- Use only the member ids listed in the prompt, and only for work_then_review or single_owner.
- For discussion, agent_ids may be empty; the platform invites the room.
- Assign work to members whose prompt/skills match the request.
- Do not assign every member to an implementation task.
- Prefer the lead as the first implementer for work_then_review.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberProfile {
    pub agent_id: String,
    pub name: String,
    pub roles: Vec<AgentRole>,
    pub description: String,
    pub prompt: String,
    pub skills: Vec<String>,
    /// `provider/model` key; empty inherits the config default, same as the agent.
    pub model: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentRole {
    Implementation,
    Review,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CoordinationInput<'a> {
    pub channel: &'a Channel,
    pub user_text: &'a str,
    pub mentioned_agent_ids: &'a [String],
    pub members: &'a [MemberProfile],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordinationDecision {
    pub mode: ChannelRunMode,
    pub plan: SpeakerPlan,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassifiedIntent {
    pub mode: ChannelRunMode,
    pub agent_ids: Vec<String>,
    pub optional_reply: Option<bool>,
}

pub trait IntentClassifier: Send + Sync {
    fn classify(&self, input: &CoordinationInput<'_>) -> Option<ClassifiedIntent>;

    /// Context-aware classification that includes recent channel dialogue snippets
    /// `(speaker_name, text)`. Defaults to `classify(input)` for mock/custom classifiers.
    fn classify_with_history(
        &self,
        input: &CoordinationInput<'_>,
        _recent_history: &[(String, String)],
    ) -> Option<ClassifiedIntent> {
        self.classify(input)
    }
}

/// Builds a short-lived model client for one coordinator decision.
pub struct ModelIntentClassifier {
    client: Arc<dyn Fn(&CoordinationInput<'_>) -> anyhow::Result<OpenAIClient> + Send + Sync>,
}

impl ModelIntentClassifier {
    pub fn new(
        client: impl Fn(&CoordinationInput<'_>) -> anyhow::Result<OpenAIClient> + Send + Sync + 'static,
    ) -> Self {
        Self {
            client: Arc::new(client),
        }
    }
}

impl IntentClassifier for ModelIntentClassifier {
    fn classify(&self, input: &CoordinationInput<'_>) -> Option<ClassifiedIntent> {
        self.classify_with_history(input, &[])
    }

    fn classify_with_history(
        &self,
        input: &CoordinationInput<'_>,
        recent_history: &[(String, String)],
    ) -> Option<ClassifiedIntent> {
        let mut client = (self.client)(input).ok()?;
        client.set_temperature(0.0);
        client.set_max_tokens(CLASSIFY_MAX_TOKENS);
        let payload = classify_user_payload_with_history(input, recent_history);
        let messages = vec![
            Message::system(COORDINATOR_SYSTEM),
            Message::user(&payload),
        ];
        let output = block_on_classify(async move {
            match tokio::time::timeout(CLASSIFY_TIMEOUT, client.chat_completion(&messages, &[]))
                .await
            {
                Ok(Ok((text, _))) => Some(text),
                Ok(Err(error)) => {
                    tracing::warn!("channel coordinator classify failed: {error}");
                    None
                }
                Err(_) => {
                    tracing::warn!("channel coordinator classify timed out");
                    None
                }
            }
        })?;
        parse_classified_intent(&output)
    }
}

pub const ROOM_TALK_CONTRACT: &str = "\
You are a member of a shared group channel.

Speak in your own voice, as a teammate in this conversation.
- Give one concise, high-signal contribution from your role's perspective.
- If you have nothing useful to add, call the `pass_turn` tool (or reply with exactly `(pass)` if tools are unavailable).
- Writing `@TheirName` in plain text is only a mention and does NOT summon them. To actually hand off a task to a teammate, call `handoff_to(target_agent, task, artifacts)`.
- Use `update_room_board` to record shared decisions, findings, or produced artifacts so teammates stay aligned.
Do not emit COMPLETED, VERIFIED, CHANGES_REQUESTED, BLOCKED, or NO_REPLY in visible chat.";

pub const COLLABORATION_CONTRACT: &str = "\
You are working as a specialist teammate in a shared channel.

Follow the assignment for this turn rather than redoing the entire user request.

Before acting:
- Read relevant prior agent posts, the Shared Room Board, and any human interjections.
- Inspect handed-off artifacts and the shared workspace.
- Recognize work that has already been completed — do not duplicate it unless verification requires it.
- Base claims on actual files, commands, and test results. Never invent command output.
- Never claim another agent's work as your own.

Collaboration tools:
- `handoff_to(target_agent, task, artifacts)`: explicitly delegate a sub-task to a teammate (plain-text `@Name` mentions do NOT summon anyone; max handoff depth is 2, never bounce work in loops).
- `update_room_board(...)`: persist key decisions, findings, open questions, or artifacts for the whole room.
- `pass_turn(reason)`: silently skip an optional turn when previous work is already complete and you have nothing concrete to add.

Never print internal tokens like COMPLETED, VERIFIED, CHANGES_REQUESTED, BLOCKED, or NO_REPLY in your visible reply.";

pub fn coordinate(input: CoordinationInput<'_>) -> CoordinationDecision {
    coordinate_with_history(input, None, &[])
}

pub fn coordinate_with(
    input: CoordinationInput<'_>,
    classifier: Option<&dyn IntentClassifier>,
) -> CoordinationDecision {
    coordinate_with_history(input, classifier, &[])
}

pub fn coordinate_with_history(
    input: CoordinationInput<'_>,
    classifier: Option<&dyn IntentClassifier>,
    recent_history: &[(String, String)],
) -> CoordinationDecision {
    // 1. Explicit @mentions always route directly to the named member(s).
    if !input.mentioned_agent_ids.is_empty() {
        return mentioned_decision(input);
    }
    // 2. Direct 1:1 chats always route straight to the single agent.
    if input.channel.is_direct() || input.channel.members.len() <= 1 {
        let lead = lead_id(input.channel);
        return single_owner(input, lead);
    }
    // 3. Explicit channel collaboration mode setting (`roundtable` = 1 wave each).
    if input
        .channel
        .collaboration_mode
        .eq_ignore_ascii_case("roundtable")
    {
        return discussion(input, false);
    }
    // 4. Explicit mode directives in channel instructions (e.g. pipeline / roundtable).
    if let Some(forced) = parse_instructions_mode(&input.channel.instructions) {
        return decision_for_forced_mode(input, forced);
    }
    // 5. Optional injected intent classifier (disabled by default in favor of deterministic Lead-first).
    if let Some(classifier) = classifier {
        if let Some(intent) = classifier.classify_with_history(&input, recent_history) {
            return apply_classified(input, intent);
        }
    }
    // 6. Default for multi-agent channels: Lead-first orchestration.
    // The Lead responds directly for simple requests or delegates via `handoff_to`.
    let lead = lead_id(input.channel);
    single_owner(input, lead)
}

fn fallback_roles(input: CoordinationInput<'_>) -> CoordinationDecision {
    let lead = lead_id(input.channel);
    single_owner(input, lead)
}

fn decision_for_forced_mode(
    input: CoordinationInput<'_>,
    mode: ChannelRunMode,
) -> CoordinationDecision {
    match mode {
        ChannelRunMode::Discussion => discussion(input, true),
        ChannelRunMode::SingleOwner => {
            let lead = lead_id(input.channel);
            single_owner(input, lead)
        }
        ChannelRunMode::WorkThenReview => {
            let lead = lead_id(input.channel);
            let reviewers = reviewer_ids(input.members, &lead);
            if reviewers.is_empty() {
                let others: Vec<String> = input
                    .channel
                    .members
                    .iter()
                    .map(|member| member.agent_id.clone())
                    .filter(|id| id != &lead)
                    .collect();
                if others.is_empty() {
                    single_owner(input, lead)
                } else {
                    work_then_review(input, lead, others)
                }
            } else {
                work_then_review(input, lead, reviewers)
            }
        }
    }
}

fn mentioned_decision(input: CoordinationInput<'_>) -> CoordinationDecision {
    let agent_ids = unique_mentioned(&input);
    if agent_ids.len() == 1 {
        return CoordinationDecision {
            mode: ChannelRunMode::SingleOwner,
            plan: SpeakerPlan {
                agent_ids,
                optional_reply: false,
                mode: ChannelRunMode::SingleOwner,
                ..SpeakerPlan::default()
            },
        };
    }
    CoordinationDecision {
        mode: ChannelRunMode::Discussion,
        plan: SpeakerPlan {
            agent_ids,
            optional_reply: false,
            mode: ChannelRunMode::Discussion,
            ..SpeakerPlan::default()
        },
    }
}

fn unique_mentioned(input: &CoordinationInput<'_>) -> Vec<String> {
    let mut agent_ids = Vec::new();
    for agent_id in input.mentioned_agent_ids {
        if input.channel.member(agent_id).is_none() {
            continue;
        }
        if !agent_ids.iter().any(|existing| existing == agent_id) {
            agent_ids.push(agent_id.clone());
        }
    }
    agent_ids
}

fn discussion(input: CoordinationInput<'_>, optional: bool) -> CoordinationDecision {
    let mut agent_ids = Vec::new();
    let lead = lead_id(input.channel);
    if input.channel.member(&lead).is_some() {
        agent_ids.push(lead);
    }
    for member in &input.channel.members {
        if !agent_ids.iter().any(|id| id == &member.agent_id) {
            agent_ids.push(member.agent_id.clone());
        }
    }
    CoordinationDecision {
        mode: ChannelRunMode::Discussion,
        plan: SpeakerPlan {
            optional_reply: optional && agent_ids.len() > 1,
            agent_ids,
            mode: ChannelRunMode::Discussion,
            ..SpeakerPlan::default()
        },
    }
}

fn single_owner(input: CoordinationInput<'_>, lead: String) -> CoordinationDecision {
    let agent_id = if input.channel.member(&lead).is_some() {
        lead
    } else {
        input
            .channel
            .members
            .first()
            .map(|member| member.agent_id.clone())
            .unwrap_or(lead)
    };
    CoordinationDecision {
        mode: ChannelRunMode::SingleOwner,
        plan: SpeakerPlan {
            agent_ids: vec![agent_id],
            optional_reply: false,
            mode: ChannelRunMode::SingleOwner,
            ..SpeakerPlan::default()
        },
    }
}

fn work_then_review(
    _input: CoordinationInput<'_>,
    lead: String,
    reviewers: Vec<String>,
) -> CoordinationDecision {
    let mut agent_ids = vec![lead];
    for reviewer in reviewers {
        if !agent_ids.iter().any(|id| id == &reviewer) {
            agent_ids.push(reviewer);
        }
    }
    CoordinationDecision {
        mode: ChannelRunMode::WorkThenReview,
        plan: SpeakerPlan {
            optional_reply: true,
            agent_ids,
            mode: ChannelRunMode::WorkThenReview,
            ..SpeakerPlan::default()
        },
    }
}

fn apply_classified(
    input: CoordinationInput<'_>,
    intent: ClassifiedIntent,
) -> CoordinationDecision {
    match intent.mode {
        ChannelRunMode::Discussion => {
            let optional = intent.optional_reply.unwrap_or(true);
            return discussion(input, optional);
        }
        ChannelRunMode::SingleOwner | ChannelRunMode::WorkThenReview => {}
    }
    let mut agent_ids = Vec::new();
    for agent_id in intent.agent_ids {
        if input.channel.member(&agent_id).is_none() {
            continue;
        }
        if !agent_ids.iter().any(|existing| existing == &agent_id) {
            agent_ids.push(agent_id);
        }
    }
    if agent_ids.is_empty() {
        return fallback_roles(input);
    }
    let mode = if agent_ids.len() <= 1 {
        ChannelRunMode::SingleOwner
    } else {
        intent.mode
    };
    if mode == ChannelRunMode::WorkThenReview {
        let lead = lead_id(input.channel);
        if let Some(index) = agent_ids.iter().position(|id| id == &lead) {
            agent_ids.swap(0, index);
        }
    }
    let optional_reply = intent.optional_reply.unwrap_or(match mode {
        ChannelRunMode::SingleOwner => false,
        ChannelRunMode::Discussion | ChannelRunMode::WorkThenReview => true,
    }) && agent_ids.len() > 1;
    CoordinationDecision {
        mode,
        plan: SpeakerPlan {
            agent_ids,
            optional_reply,
            mode,
            ..SpeakerPlan::default()
        },
    }
}

fn lead_id(channel: &Channel) -> String {
    if channel.member(&channel.lead_agent_id).is_some() {
        channel.lead_agent_id.clone()
    } else {
        channel
            .members
            .first()
            .map(|member| member.agent_id.clone())
            .unwrap_or_else(|| channel.lead_agent_id.clone())
    }
}

/// Model the invisible coordinator should call.
///
/// Prefer an explicit `coordinator_model` override, then the lead agent's
/// pinned model. `None` means inherit the config default, same as a lead
/// with an empty model field.
pub fn coordinator_model_key(
    input: &CoordinationInput<'_>,
    coordinator_model: Option<&str>,
) -> Option<String> {
    if let Some(key) = coordinator_model
        .map(str::trim)
        .filter(|key| !key.is_empty())
    {
        return Some(key.to_string());
    }
    let lead = lead_id(input.channel);
    input
        .members
        .iter()
        .find(|profile| profile.agent_id == lead)
        .map(|profile| profile.model.trim())
        .filter(|model| !model.is_empty())
        .map(str::to_string)
}

fn reviewer_ids(members: &[MemberProfile], lead: &str) -> Vec<String> {
    members
        .iter()
        .filter(|profile| {
            profile.agent_id != lead && profile.roles.iter().any(|role| *role == AgentRole::Review)
        })
        .map(|profile| profile.agent_id.clone())
        .collect()
}

pub fn parse_instructions_mode(instructions: &str) -> Option<ChannelRunMode> {
    let lower = instructions.to_ascii_lowercase();
    if lower.contains("sequential review")
        || lower.contains("work then review")
        || lower.contains("pipeline")
        || lower.contains("协作流水线")
    {
        Some(ChannelRunMode::WorkThenReview)
    } else if lower.contains("single owner") || lower.contains("只派") {
        Some(ChannelRunMode::SingleOwner)
    } else if lower.contains("roundtable")
        || lower.contains("圆桌")
        || lower.contains("discussion")
        || lower.contains("群聊")
    {
        Some(ChannelRunMode::Discussion)
    } else {
        None
    }
}

pub fn parse_classified_intent(raw: &str) -> Option<ClassifiedIntent> {
    let json = extract_json_object(raw)?;
    let parsed: RawClassifiedIntent = serde_json::from_str(&json).ok()?;
    let mode = parse_mode(&parsed.mode)?;
    Some(ClassifiedIntent {
        mode,
        agent_ids: parsed.agent_ids.unwrap_or_default(),
        optional_reply: parsed.optional_reply,
    })
}

#[derive(Deserialize)]
struct RawClassifiedIntent {
    mode: String,
    #[serde(default)]
    agent_ids: Option<Vec<String>>,
    #[serde(default)]
    optional_reply: Option<bool>,
}

fn parse_mode(value: &str) -> Option<ChannelRunMode> {
    match value
        .trim()
        .to_ascii_lowercase()
        .replace('-', "_")
        .replace(' ', "_")
        .as_str()
    {
        "discussion" | "discuss" | "group" | "group_chat" => Some(ChannelRunMode::Discussion),
        "single_owner" | "singleowner" | "solo" => Some(ChannelRunMode::SingleOwner),
        "work_then_review" | "workthenreview" | "review" | "pipeline" => {
            Some(ChannelRunMode::WorkThenReview)
        }
        _ => None,
    }
}

fn extract_json_object(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let unfenced = if trimmed.starts_with("```") {
        let rest = trimmed.trim_start_matches('`');
        let rest = rest
            .strip_prefix("json")
            .or_else(|| rest.strip_prefix("JSON"))
            .unwrap_or(rest)
            .trim();
        rest.strip_suffix("```").unwrap_or(rest).trim().to_string()
    } else {
        trimmed.to_string()
    };
    let start = unfenced.find('{')?;
    let end = unfenced.rfind('}')?;
    if end < start {
        return None;
    }
    Some(unfenced[start..=end].to_string())
}

#[cfg(test)]
fn classify_user_payload(input: &CoordinationInput<'_>) -> String {
    classify_user_payload_with_history(input, &[])
}

fn classify_user_payload_with_history(
    input: &CoordinationInput<'_>,
    recent_history: &[(String, String)],
) -> String {
    let lead = lead_id(input.channel);
    let mut members = String::new();
    for profile in input.members {
        let roles = profile
            .roles
            .iter()
            .map(|role| match role {
                AgentRole::Implementation => "implementation",
                AgentRole::Review => "review",
            })
            .collect::<Vec<_>>()
            .join("+");
        let lead_mark = if profile.agent_id == lead {
            " [lead]"
        } else {
            ""
        };
        members.push_str(&format!(
            "- {} (id={}, roles={}){lead_mark}\n",
            profile.name, profile.agent_id, roles
        ));
        let description = clip(&profile.description, MAX_DESCRIPTION_CHARS);
        if !description.is_empty() {
            members.push_str(&format!("  description: {description}\n"));
        }
        if !profile.skills.is_empty() {
            members.push_str(&format!("  skills: {}\n", profile.skills.join(", ")));
        }
        let prompt = clip(&profile.prompt, MAX_PROMPT_CHARS);
        if !prompt.is_empty() {
            members.push_str(&format!("  prompt: {prompt}\n"));
        }
    }
    let mut history_section = String::new();
    if !recent_history.is_empty() {
        history_section.push_str("\nRecent channel dialogue (oldest → newest):\n");
        for (speaker, text) in recent_history {
            let clipped = clip(text, 240);
            if !clipped.is_empty() {
                history_section.push_str(&format!("- {speaker}: {clipped}\n"));
            }
        }
    }
    format!(
        "Channel: {}\nInstructions: {}\nMembers:\n{members}{history_section}\nHuman:\n{}",
        input.channel.display_title(),
        if input.channel.instructions.trim().is_empty() {
            "(none)"
        } else {
            input.channel.instructions.as_str()
        },
        input.user_text
    )
}

fn clip(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let clipped: String = trimmed.chars().take(max_chars).collect();
    format!("{clipped}…")
}

fn block_on_classify<T: Send>(fut: impl std::future::Future<Output = Option<T>> + Send) -> Option<T> {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => match handle.runtime_flavor() {
            tokio::runtime::RuntimeFlavor::CurrentThread => std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .ok()?
                            .block_on(fut)
                    })
                    .join()
                    .ok()
                    .flatten()
            }),
            _ => tokio::task::block_in_place(|| handle.block_on(fut)),
        },
        Err(_) => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?
            .block_on(fut),
    }
}

impl MemberProfile {
    pub fn from_id(agent_id: &str) -> Self {
        Self {
            agent_id: agent_id.to_string(),
            name: agent_id.to_string(),
            roles: infer_roles(agent_id, "", ""),
            description: String::new(),
            prompt: String::new(),
            skills: Vec::new(),
            model: String::new(),
        }
    }

    pub fn from_def(agent: &crate::agent_registry::AgentDef) -> Self {
        Self {
            agent_id: agent.id.clone(),
            name: agent.name.clone(),
            roles: infer_roles(&agent.name, &agent.system_prompt, &agent.description),
            description: agent.description.clone(),
            prompt: agent.system_prompt.clone(),
            skills: agent.skills.clone(),
            model: agent.model.clone(),
        }
    }

    pub fn from_channel(channel: &Channel) -> Vec<Self> {
        channel
            .members
            .iter()
            .map(|member| Self::from_id(&member.agent_id))
            .collect()
    }
}

pub fn infer_roles(name: &str, prompt: &str, description: &str) -> Vec<AgentRole> {
    const REVIEW_NEEDLES: &[&str] = &[
        "debug", "review", "test", "qa", "verify", "审查", "调试", "测试", "核对",
    ];
    const IMPL_NEEDLES: &[&str] = &[
        "code",
        "implement",
        "writer",
        "build",
        "实现",
        "编写",
        "coder",
    ];
    const EXPLICIT_REVIEW_PHRASES: &[&str] = &[
        "you are a reviewer",
        "you are the reviewer",
        "code reviewer",
        "qa engineer",
        "review changes",
        "review other",
        "verify others",
        "debugger",
        "代码审查",
        "负责审查",
        "负责测试",
        "负责调试",
    ];

    let identity = format!("{name} {description}").to_ascii_lowercase();
    let mut roles = Vec::new();
    if REVIEW_NEEDLES
        .iter()
        .any(|needle| identity.contains(needle))
    {
        roles.push(AgentRole::Review);
    }
    if IMPL_NEEDLES
        .iter()
        .any(|needle| identity.contains(needle))
    {
        roles.push(AgentRole::Implementation);
    }

    if roles.is_empty() {
        let prompt_lower = prompt.to_ascii_lowercase();
        let is_explicit_reviewer = EXPLICIT_REVIEW_PHRASES
            .iter()
            .any(|needle| prompt_lower.contains(needle));
        if is_explicit_reviewer {
            roles.push(AgentRole::Review);
        }
        let scrubbed_prompt = prompt_lower.replace("code review", "");
        if IMPL_NEEDLES
            .iter()
            .any(|needle| scrubbed_prompt.contains(needle))
            || roles.is_empty()
        {
            roles.push(AgentRole::Implementation);
        }
    }
    roles
}

#[cfg(test)]
pub(crate) struct FixedIntentClassifier {
    pub intent: ClassifiedIntent,
}

#[cfg(test)]
impl IntentClassifier for FixedIntentClassifier {
    fn classify(&self, _: &CoordinationInput<'_>) -> Option<ClassifiedIntent> {
        Some(self.intent.clone())
    }
}

#[cfg(test)]
struct PanicClassifier;

#[cfg(test)]
impl IntentClassifier for PanicClassifier {
    fn classify(&self, _: &CoordinationInput<'_>) -> Option<ClassifiedIntent> {
        panic!("classifier must not run when hard rules already decided");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::{Channel, ChannelMembership, MembershipRole};

    fn team() -> (Channel, Vec<MemberProfile>) {
        let channel = Channel {
            id: "ch".into(),
            title: "lab".into(),
            project_id: "__adhoc_chat__".into(),
            lead_agent_id: "coder".into(),
            session_id: "s".into(),
            instructions: String::new(),
            collaboration_mode: "lead".into(),
            unread_count: 0,
            created_at: String::new(),
            updated_at: String::new(),
            members: vec![
                ChannelMembership {
                    channel_id: "ch".into(),
                    agent_id: "coder".into(),
                    role: MembershipRole::Lead,
                    joined_at: String::new(),
                },
                ChannelMembership {
                    channel_id: "ch".into(),
                    agent_id: "debugger".into(),
                    role: MembershipRole::Member,
                    joined_at: String::new(),
                },
            ],
        };
        let members = vec![
            MemberProfile {
                agent_id: "coder".into(),
                name: "Coder".into(),
                roles: vec![AgentRole::Implementation],
                description: "Implements in the shared workspace.".into(),
                prompt: "You implement software. Create files and run them.".into(),
                skills: vec!["python".into()],
                model: "acme/coder".into(),
            },
            MemberProfile {
                agent_id: "debugger".into(),
                name: "Debugger".into(),
                roles: vec![AgentRole::Review],
                description: "Reviews and debugs other agents' work.".into(),
                prompt: "You are a debugger. Do not implement from scratch. Run the code and report concrete issues.".into(),
                skills: Vec::new(),
                model: "acme/debugger".into(),
            },
        ];
        (channel, members)
    }

    #[test]
    fn unaddressed_team_defaults_to_lead_first() {
        let (channel, members) = team();
        let decision = coordinate(CoordinationInput {
            channel: &channel,
            user_text: "随便说点什么",
            mentioned_agent_ids: &[],
            members: &members,
        });
        assert_eq!(decision.mode, ChannelRunMode::SingleOwner);
        assert_eq!(decision.plan.agent_ids, ["coder"]);
        assert!(!decision.plan.optional_reply);
    }

    #[test]
    fn roundtable_mode_invites_all_members_for_one_wave() {
        let (mut channel, members) = team();
        channel.collaboration_mode = "roundtable".into();
        let decision = coordinate_with(
            CoordinationInput {
                channel: &channel,
                user_text: "聊聊方案风险",
                mentioned_agent_ids: &[],
                members: &members,
            },
            Some(&PanicClassifier),
        );
        assert_eq!(decision.mode, ChannelRunMode::Discussion);
        assert_eq!(decision.plan.agent_ids, ["coder", "debugger"]);
        assert!(!decision.plan.optional_reply);
    }

    #[test]
    fn mentions_skip_the_classifier() {
        let (channel, members) = team();
        let decision = coordinate_with(
            CoordinationInput {
                channel: &channel,
                user_text: "hello",
                mentioned_agent_ids: &["debugger".into()],
                members: &members,
            },
            Some(&PanicClassifier),
        );
        assert_eq!(decision.mode, ChannelRunMode::SingleOwner);
        assert_eq!(decision.plan.agent_ids, ["debugger"]);
        assert!(!decision.plan.optional_reply);
    }

    #[test]
    fn classifier_can_require_the_whole_room() {
        let (channel, members) = team();
        let classifier = FixedIntentClassifier {
            intent: ClassifiedIntent {
                mode: ChannelRunMode::Discussion,
                agent_ids: vec!["coder".into(), "debugger".into()],
                optional_reply: Some(false),
            },
        };
        let decision = coordinate_with(
            CoordinationInput {
                channel: &channel,
                user_text: "please each say who you are",
                mentioned_agent_ids: &[],
                members: &members,
            },
            Some(&classifier),
        );
        assert_eq!(decision.mode, ChannelRunMode::Discussion);
        assert!(!decision.plan.optional_reply);
        assert_eq!(decision.plan.agent_ids, ["coder", "debugger"]);
    }

    #[test]
    fn classifier_discussion_invites_the_room_not_the_roster() {
        let (channel, members) = team();
        let classifier = FixedIntentClassifier {
            intent: ClassifiedIntent {
                mode: ChannelRunMode::Discussion,
                agent_ids: vec!["ghost".into(), "debugger".into()],
                optional_reply: Some(true),
            },
        };
        let decision = coordinate_with(
            CoordinationInput {
                channel: &channel,
                user_text: "hi",
                mentioned_agent_ids: &[],
                members: &members,
            },
            Some(&classifier),
        );
        assert_eq!(decision.mode, ChannelRunMode::Discussion);
        assert_eq!(decision.plan.agent_ids, ["coder", "debugger"]);
        assert!(decision.plan.optional_reply);
    }

    #[test]
    fn empty_classifier_ids_still_discuss_the_room() {
        let (channel, members) = team();
        let classifier = FixedIntentClassifier {
            intent: ClassifiedIntent {
                mode: ChannelRunMode::Discussion,
                agent_ids: vec![],
                optional_reply: Some(true),
            },
        };
        let decision = coordinate_with(
            CoordinationInput {
                channel: &channel,
                user_text: "hi",
                mentioned_agent_ids: &[],
                members: &members,
            },
            Some(&classifier),
        );
        assert_eq!(decision.mode, ChannelRunMode::Discussion);
        assert_eq!(decision.plan.agent_ids, ["coder", "debugger"]);
        assert!(decision.plan.optional_reply);
    }

    #[test]
    fn parse_intro_json_is_required_discussion() {
        let intent = parse_classified_intent(
            "```json\n{\"mode\":\"Discussion\",\"agent_ids\":[\"coder\",\"debugger\"],\"optional_reply\":false}\n```",
        )
        .expect("json");
        assert_eq!(intent.mode, ChannelRunMode::Discussion);
        assert_eq!(intent.optional_reply, Some(false));
        assert_eq!(intent.agent_ids, ["coder", "debugger"]);
    }

    #[test]
    fn parse_rejects_unknown_mode() {
        assert!(parse_classified_intent(r#"{"mode":"party","agent_ids":["coder"]}"#).is_none());
    }

    #[test]
    fn classifier_payload_includes_member_prompts() {
        let (channel, members) = team();
        let payload = classify_user_payload(&CoordinationInput {
            channel: &channel,
            user_text: "fix the crash",
            mentioned_agent_ids: &[],
            members: &members,
        });
        assert!(payload.contains("You implement software"));
        assert!(payload.contains("Do not implement from scratch"));
        assert!(payload.contains("skills: python"));
        assert!(payload.contains("Reviews and debugs"));
    }

    #[test]
    fn classifier_payload_clips_long_prompts() {
        let (channel, mut members) = team();
        members[0].prompt = "x".repeat(MAX_PROMPT_CHARS + 80);
        let payload = classify_user_payload(&CoordinationInput {
            channel: &channel,
            user_text: "hi",
            mentioned_agent_ids: &[],
            members: &members,
        });
        assert!(payload.contains('…'));
        assert!(!payload.contains(&"x".repeat(MAX_PROMPT_CHARS + 80)));
    }

    #[test]
    fn classifier_payload_with_history_includes_recent_room_dialogue() {
        let (channel, members) = team();
        let history = vec![
            ("Human".to_string(), "Fix the JWT expiry race".to_string()),
            ("Coder".to_string(), "Patched auth/jwt.rs, ready for review".to_string()),
        ];
        let payload = classify_user_payload_with_history(
            &CoordinationInput {
                channel: &channel,
                user_text: "继续，顺便把单测也补了",
                mentioned_agent_ids: &[],
                members: &members,
            },
            &history,
        );
        assert!(payload.contains("Recent channel dialogue"));
        assert!(payload.contains("Fix the JWT expiry race"));
        assert!(payload.contains("Patched auth/jwt.rs"));
    }

    #[test]
    fn coordinator_uses_the_lead_model_by_default() {
        let (channel, members) = team();
        let key = coordinator_model_key(
            &CoordinationInput {
                channel: &channel,
                user_text: "hi",
                mentioned_agent_ids: &[],
                members: &members,
            },
            None,
        );
        assert_eq!(key.as_deref(), Some("acme/coder"));
    }

    #[test]
    fn coordinator_override_beats_the_lead_model() {
        let (channel, members) = team();
        let key = coordinator_model_key(
            &CoordinationInput {
                channel: &channel,
                user_text: "hi",
                mentioned_agent_ids: &[],
                members: &members,
            },
            Some("acme/cheap"),
        );
        assert_eq!(key.as_deref(), Some("acme/cheap"));
    }

    #[test]
    fn empty_lead_model_inherits_the_config_default() {
        let (channel, mut members) = team();
        members[0].model.clear();
        let key = coordinator_model_key(
            &CoordinationInput {
                channel: &channel,
                user_text: "hi",
                mentioned_agent_ids: &[],
                members: &members,
            },
            None,
        );
        assert_eq!(key, None);
    }

    #[test]
    fn infer_roles_prioritizes_name_and_description_over_prompt_verify_words() {
        let coder_roles = infer_roles(
            "Coder",
            "Write clean Rust and always run tests to verify your changes.",
            "",
        );
        assert_eq!(coder_roles, vec![AgentRole::Implementation]);

        let reviewer_from_prompt = infer_roles(
            "Helper",
            "You are a code reviewer. Review changes carefully.",
            "",
        );
        assert_eq!(reviewer_from_prompt, vec![AgentRole::Review]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn block_on_classify_does_not_panic_under_current_thread_runtime() {
        let res = block_on_classify(async { Some("classified".to_string()) });
        assert_eq!(res.as_deref(), Some("classified"));
    }
}
