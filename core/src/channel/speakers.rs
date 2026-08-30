use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use super::Channel;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakerPlan {
    pub agent_ids: Vec<String>,
    pub optional_reply: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriorSpeaker {
    pub agent_id: String,
    pub name: String,
    pub status: String,
}

/// Who should take a turn after a human post, and whether silence is allowed.

/// Unaddressed Team messages give every member a chance to speak.
/// `@` mentions those agents only. Direct (one member) is always required.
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
