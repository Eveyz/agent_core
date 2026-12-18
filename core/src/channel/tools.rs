//! First-class native Channel collaboration tools (Grok-Bots style).
//!
//! Replaces fragile last-line text magic tokens (`NO_REPLY`, `COMPLETED`, regex
//! `@Name` scraping) with structured, schema-validated tool calls:
//! - `handoff_to`: delegate or invite a teammate with an explicit task & artifacts
//! - `pass_turn`: decline to speak cleanly without leaking tokens to the user
//! - `update_room_board`: update shared room state (goal, decisions, open questions, notes, artifacts)

use anyhow::{Result, bail};
use async_trait::async_trait;
use chrono::Utc;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::tools::{Tool, ToolRegistry};

use super::coordinate::MemberProfile;
use super::room::ChannelRoom;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffRequest {
    pub to_agent_id: String,
    pub to_agent_name: String,
    pub task: String,
    #[serde(default)]
    pub artifacts: Vec<String>,
}

/// Structured collaboration signals collected from native tools during one speaker turn.
#[derive(Debug, Clone, Default)]
pub struct ChannelTurnSignals {
    pub passed: bool,
    pub pass_reason: Option<String>,
    pub handoffs: Vec<HandoffRequest>,
    pub board_updated: bool,
}

#[derive(Clone)]
pub struct ChannelToolContext {
    pub channel_id: String,
    pub run_id: String,
    pub speaker_id: String,
    pub speaker_name: String,
    pub members: Vec<MemberProfile>,
    pub room: ChannelRoom,
    pub signals: Arc<Mutex<ChannelTurnSignals>>,
    /// False at max handoff depth or on Lead's final synthesis turn to prevent loops.
    pub allow_handoff: bool,
}

impl ChannelToolContext {
    pub fn new(
        channel_id: String,
        run_id: String,
        speaker_id: String,
        speaker_name: String,
        members: Vec<MemberProfile>,
        room: ChannelRoom,
    ) -> Self {
        Self {
            channel_id,
            run_id,
            speaker_id,
            speaker_name,
            members,
            room,
            signals: Arc::new(Mutex::new(ChannelTurnSignals::default())),
            allow_handoff: true,
        }
    }

    pub fn with_allow_handoff(mut self, allow: bool) -> Self {
        self.allow_handoff = allow;
        self
    }

    pub fn snapshot_signals(&self) -> ChannelTurnSignals {
        self.signals.lock().clone()
    }

    fn resolve_member(&self, query: &str) -> Option<&MemberProfile> {
        let needle = query.trim().trim_start_matches('@').replace(' ', "_");
        if needle.is_empty() {
            return None;
        }
        self.members.iter().find(|member| {
            member.agent_id.eq_ignore_ascii_case(&needle)
                || member.name.replace(' ', "_").eq_ignore_ascii_case(&needle)
                || member
                    .name
                    .eq_ignore_ascii_case(query.trim().trim_start_matches('@'))
        })
    }
}

pub fn register_channel_tools(registry: &mut ToolRegistry, ctx: ChannelToolContext) {
    if ctx.allow_handoff && ctx.members.len() > 1 {
        registry.register(Box::new(HandoffToTool { ctx: ctx.clone() }));
    }
    registry.register(Box::new(PassTurnTool { ctx: ctx.clone() }));
    registry.register(Box::new(UpdateRoomBoardTool { ctx }));
}

struct HandoffToTool {
    ctx: ChannelToolContext,
}

#[async_trait]
impl Tool for HandoffToTool {
    fn name(&self) -> &str {
        "handoff_to"
    }

    fn description(&self) -> &str {
        "Hand off a specific sub-task, question, or review request to another member of this channel. \
         Writing @Name in plain text does NOT summon a teammate — call this tool when you genuinely need \
         a specialist to act (bounded to max handoff depth 2; multiple read-only teammates can run in parallel). \
         Make `task` self-contained with all concrete inputs (URLs, IDs, findings, workspace file paths) the teammate needs."
    }

    fn parameters_schema(&self) -> Value {
        let member_names: Vec<String> = self
            .ctx
            .members
            .iter()
            .filter(|m| m.agent_id != self.ctx.speaker_id)
            .map(|m| m.name.clone())
            .collect();
        json!({
            "type": "object",
            "properties": {
                "target_agent": {
                    "type": "string",
                    "description": format!(
                        "Name or ID of the teammate to hand off to. Available teammates: {}",
                        if member_names.is_empty() { "(none)".to_string() } else { member_names.join(", ") }
                    )
                },
                "task": {
                    "type": "string",
                    "description": "Self-contained task brief for the teammate: include concrete inputs (URLs/ASINs/IDs, key findings, constraints, or workspace paths) so they can act immediately without asking for missing context."
                },
                "artifacts": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional workspace-relative file paths produced or referenced for the teammate."
                }
            },
            "required": ["target_agent", "task"]
        })
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let target = args["target_agent"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("missing 'target_agent'"))?;
        let task = args["task"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("missing 'task'"))?;
        let artifacts: Vec<String> = args
            .get("artifacts")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::trim))
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        let Some(member) = self.ctx.resolve_member(target) else {
            let available: Vec<&str> = self
                .ctx
                .members
                .iter()
                .filter(|m| m.agent_id != self.ctx.speaker_id)
                .map(|m| m.name.as_str())
                .collect();
            bail!(
                "teammate '{target}' is not in this channel. Available teammates: {}",
                available.join(", ")
            );
        };
        if member.agent_id == self.ctx.speaker_id {
            bail!("cannot hand off to yourself ('{}')", member.name);
        }

        let to_agent_id = member.agent_id.clone();
        let to_agent_name = member.name.clone();
        let room = self.ctx.room.clone();
        let run_id = self.ctx.run_id.clone();
        let from_id = self.ctx.speaker_id.clone();
        let task_owned = task.to_string();
        let artifacts_clone = artifacts.clone();
        let to_id_for_db = to_agent_id.clone();

        let enqueued = tokio::task::spawn_blocking(move || {
            room.enqueue_handoff_turn(
                &run_id,
                &from_id,
                &to_id_for_db,
                &task_owned,
                &artifacts_clone,
            )
        })
        .await??;

        self.ctx.signals.lock().handoffs.push(HandoffRequest {
            to_agent_id: to_agent_id.clone(),
            to_agent_name: to_agent_name.clone(),
            task: task.to_string(),
            artifacts,
        });

        if enqueued {
            Ok(format!(
                "Handed off to @{} ({to_agent_id}). Their turn is queued with your task.",
                to_agent_name
            ))
        } else {
            Ok(format!(
                "Could not schedule @{} ({to_agent_id}): they are already queued, already spoke in this run, or the maximum handoff depth ({}) was reached. Conclude with your findings so control returns to the user.",
                to_agent_name,
                super::MAX_HANDOFF_DEPTH
            ))
        }
    }
}

struct PassTurnTool {
    ctx: ChannelToolContext,
}

#[async_trait]
impl Tool for PassTurnTool {
    fn name(&self) -> &str {
        "pass_turn"
    }

    fn description(&self) -> &str {
        "Silently pass your turn when earlier teammates already covered the topic or no action is \
         needed from your role. After calling pass_turn, end your turn with no extra reply."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "reason": {
                    "type": "string",
                    "description": "Optional brief internal reason for passing (not shown as a chat bubble)."
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let reason = args
            .get("reason")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut signals = self.ctx.signals.lock();
        signals.passed = true;
        signals.pass_reason = reason;
        Ok("Turn marked as passed. End your response now without extra text.".to_string())
    }
}

struct UpdateRoomBoardTool {
    ctx: ChannelToolContext,
}

#[async_trait]
impl Tool for UpdateRoomBoardTool {
    fn name(&self) -> &str {
        "update_room_board"
    }

    fn description(&self) -> &str {
        "Update the shared Channel Room Board visible to all teammates in this channel. Use this to \
         record agreed decisions, shared findings, open questions, or key workspace artifacts so \
         teammates stay aligned without repeating work."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "goal": { "type": "string", "description": "Current shared goal (replaces existing goal if set)." },
                "status": { "type": "string", "description": "Short status label (e.g. 'investigating', 'implementing', 'verifying', 'done')." },
                "add_decisions": { "type": "array", "items": { "type": "string" }, "description": "New decisions agreed upon." },
                "add_open_questions": { "type": "array", "items": { "type": "string" }, "description": "Open questions or blockers." },
                "resolve_questions": { "type": "array", "items": { "type": "string" }, "description": "Exact or substring text of resolved questions to remove." },
                "add_notes": { "type": "array", "items": { "type": "string" }, "description": "Concise shared findings/facts." },
                "add_artifacts": { "type": "array", "items": { "type": "string" }, "description": "Key file paths produced or verified." }
            }
        })
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let room = self.ctx.room.clone();
        let channel_id = self.ctx.channel_id.clone();
        let speaker_name = self.ctx.speaker_name.clone();

        let board = tokio::task::spawn_blocking(move || -> Result<super::RoomBoard> {
            let mut board = room.store().load_room_board(&channel_id)?;
            if let Some(goal) = args.get("goal").and_then(|v| v.as_str()).map(str::trim)
                && !goal.is_empty()
            {
                board.goal = goal.to_string();
            }
            if let Some(status) = args.get("status").and_then(|v| v.as_str()).map(str::trim)
                && !status.is_empty()
            {
                board.status = status.to_string();
            }
            push_unique_strings(&mut board.decisions, &args["add_decisions"], 20);
            push_unique_strings(&mut board.open_questions, &args["add_open_questions"], 15);
            if let Some(resolved) = args.get("resolve_questions").and_then(|v| v.as_array()) {
                for item in resolved.iter().filter_map(|v| v.as_str()) {
                    let needle = item.trim().to_ascii_lowercase();
                    if !needle.is_empty() {
                        board
                            .open_questions
                            .retain(|q| !q.to_ascii_lowercase().contains(&needle));
                    }
                }
            }
            push_unique_strings(&mut board.notes, &args["add_notes"], 20);
            push_unique_strings(&mut board.artifacts, &args["add_artifacts"], 30);
            board.updated_by = speaker_name;
            board.updated_at = Utc::now().to_rfc3339();
            room.store().save_room_board(&channel_id, &board)?;
            Ok(board)
        })
        .await??;

        self.ctx.signals.lock().board_updated = true;
        Ok(format!("Room board updated:\n{}", board.render_markdown()))
    }
}

fn push_unique_strings(target: &mut Vec<String>, source: &Value, cap: usize) {
    let Some(arr) = source.as_array() else {
        return;
    };
    for item in arr
        .iter()
        .filter_map(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !target.iter().any(|existing| existing == item) {
            target.push(item.to_string());
        }
    }
    if target.len() > cap {
        let excess = target.len() - cap;
        target.drain(0..excess);
    }
}
