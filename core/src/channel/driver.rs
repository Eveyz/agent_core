//! Core-owned Channel execution driver.
//!
//! Previously lived inside `app/src-tauri/src/lib.rs` (~460 lines of Tauri glue
//! coupled to `SwarmCoordinator`, `agent_conversations`, and 400ms workspace
//! polling). Living in `agent_core` lets Desktop, CLI, Gateway, and integration
//! tests share one clean execution engine with:
//! - Direct `WorkspaceLeaseManager` leases (zero Swarm baggage, zero polling)
//! - True parallel execution for read-only speaker batches (`JoinSet`)
//! - Native Grok-Bots tools (`handoff_to`, `pass_turn`, `update_room_board`)
//! - Static KV-Cache-safe `system_prompt` + dynamic `trailing_turn_context`
//! - Real persona `AgentMemory`, rolling channel summary, and human interjections

use anyhow::{Result, anyhow};
use std::sync::Arc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::agent_messaging::{ActiveAgentRuns, AgentRunLane};
use crate::agent_registry::{
    self, CustomAgentContextMode, CustomAgentInvocation, CustomAgentRunner,
};
use crate::memory::storage::Storage;
use crate::runtime::{ApprovalResolver, Brain};
use crate::session::SessionManager;
use crate::types::EventSender;

use super::coordinate::MemberProfile;
use super::room::{AgentTurnLedger, AgentTurnStatus, ChannelRoom, SpeakerOutput};
use super::speakers::{
    ChannelRunMode, PriorSpeaker, SpeakerPlan, TurnOutcome, dynamic_round_brief,
    parse_turn_outcome, resolve_run_mode, speaker_assignment, speaker_plan,
    static_channel_orchestration, visible_turn_text,
};
use super::tools::ChannelToolContext;
use super::workspace_lease::{WorkspaceAccess, WorkspaceLeaseManager, access_for_agent};

/// Handle returned by [`ChannelEventSink::begin_turn`] that stays alive for the
/// duration of one speaker turn (forwarding stream events and routing approvals).
pub struct TurnEventRegistration {
    pub event_tx: Option<EventSender>,
    pub approval_resolver: Option<ApprovalResolver>,
    /// RAII cleanup token dropped when the speaker turn finishes.
    pub _guard: Option<Box<dyn std::any::Any + Send>>,
}

impl Default for TurnEventRegistration {
    fn default() -> Self {
        Self {
            event_tx: None,
            approval_resolver: None,
            _guard: None,
        }
    }
}

/// Surface-agnostic hook for streaming events, approvals, and run lifecycle
/// notifications (implemented by Tauri desktop, or [`NoopChannelEventSink`] for
/// CLI / Gateway / headless tests).
pub trait ChannelEventSink: Send + Sync {
    fn begin_turn(
        &self,
        channel_id: &str,
        agent_id: &str,
        turn_id: &str,
        pending_user_input: Option<String>,
    ) -> TurnEventRegistration;

    /// Called after each speaker turn settles and when a run reaches a terminal
    /// state so UIs refresh immediately without relying on polling.
    fn on_run_updated(&self, channel_id: &str, run_id: &str);
}

#[derive(Default)]
pub struct NoopChannelEventSink;

impl ChannelEventSink for NoopChannelEventSink {
    fn begin_turn(
        &self,
        _channel_id: &str,
        _agent_id: &str,
        _turn_id: &str,
        _pending_user_input: Option<String>,
    ) -> TurnEventRegistration {
        TurnEventRegistration::default()
    }

    fn on_run_updated(&self, _channel_id: &str, _run_id: &str) {}
}

/// Reusable async Channel execution engine owned by `agent_core`.
#[derive(Clone)]
pub struct ChannelDriver {
    storage: Storage,
    brain_provider: Arc<dyn Fn() -> Arc<Brain> + Send + Sync>,
    session_manager: Arc<SessionManager>,
    active_agent_runs: ActiveAgentRuns,
    workspace_leases: WorkspaceLeaseManager,
    sink: Arc<dyn ChannelEventSink>,
}

impl ChannelDriver {
    pub fn new(
        storage: Storage,
        brain_provider: Arc<dyn Fn() -> Arc<Brain> + Send + Sync>,
        session_manager: Arc<SessionManager>,
        active_agent_runs: ActiveAgentRuns,
        workspace_leases: WorkspaceLeaseManager,
        sink: Arc<dyn ChannelEventSink>,
    ) -> Self {
        Self {
            storage,
            brain_provider,
            session_manager,
            active_agent_runs,
            workspace_leases,
            sink,
        }
    }

    pub fn workspace_leases(&self) -> &WorkspaceLeaseManager {
        &self.workspace_leases
    }

    /// Execute `run_id` to completion (or cancellation/failure), running read-only
    /// turn waves concurrently and mutating turns exclusively.
    pub async fn drive_run(&self, room: ChannelRoom, run_id: String) -> Result<()> {
        let cancel_token = room.run_cancel_token(&run_id);
        let run = room.store().run(&run_id)?;
        let channel_id = run.channel_id.clone();
        let channel = room.store().get(&channel_id)?;
        let plan: SpeakerPlan = if run.speaker_plan_json.is_empty() {
            speaker_plan(&channel, &[])?
        } else {
            serde_json::from_str(&run.speaker_plan_json)?
        };
        let mode = resolve_run_mode(&channel, &plan);
        let channel_title = super::resolved_title(&channel, &self.storage);

        loop {
            let current = room.store().run(&run_id)?;
            if cancel_token.is_cancelled()
                || current.status == super::ChannelRunStatus::Cancelled
                || current.status == super::ChannelRunStatus::Cancelling
                || current.status.is_terminal()
            {
                break;
            }

            // Refresh members in case someone was added while the run was open.
            let latest_channel = room.store().get(&channel_id)?;
            let members: Vec<MemberProfile> = latest_channel
                .members
                .iter()
                .map(|member| {
                    agent_registry::get(&self.storage, &member.agent_id)
                        .map(|agent| MemberProfile::from_def(&agent))
                        .unwrap_or_else(|_| MemberProfile::from_id(&member.agent_id))
                })
                .collect();
            let member_names: Vec<String> = members.iter().map(|m| m.name.clone()).collect();

            let storage_for_ro = self.storage.clone();
            let batch = room.claim_next_turn_batch(&run_id, |agent_id| {
                agent_registry::get(&storage_for_ro, agent_id)
                    .map(|agent| access_for_agent(&agent) == WorkspaceAccess::Read)
                    .unwrap_or(false)
            })?;
            if batch.is_empty() {
                break;
            }

            let prior = collect_prior_speakers(&room, &self.storage, &run_id)?;

            if batch.len() == 1 {
                let turn = batch.into_iter().next().unwrap();
                self.execute_and_finish_turn(
                    &room,
                    &run_id,
                    &channel_id,
                    &channel_title,
                    &latest_channel.session_id,
                    &current.goal,
                    mode,
                    &plan,
                    &members,
                    &member_names,
                    &prior,
                    turn,
                    cancel_token.clone(),
                )
                .await?;
            } else {
                // Parallel read-only speaker wave! Signal frontend before spawning so
                // parallel live turn buckets activate immediately instead of queuing.
                self.sink.on_run_updated(&channel_id, &run_id);
                let mut set = JoinSet::new();
                for turn in batch {
                    let driver = self.clone();
                    let room_c = room.clone();
                    let run_id_c = run_id.clone();
                    let channel_id_c = channel_id.clone();
                    let channel_title_c = channel_title.clone();
                    let session_id_c = latest_channel.session_id.clone();
                    let goal_c = current.goal.clone();
                    let plan_c = plan.clone();
                    let members_c = members.clone();
                    let member_names_c = member_names.clone();
                    let prior_c = prior.clone();
                    let cancel_c = cancel_token.clone();
                    set.spawn(async move {
                        driver
                            .execute_and_finish_turn(
                                &room_c,
                                &run_id_c,
                                &channel_id_c,
                                &channel_title_c,
                                &session_id_c,
                                &goal_c,
                                mode,
                                &plan_c,
                                &members_c,
                                &member_names_c,
                                &prior_c,
                                turn,
                                cancel_c,
                            )
                            .await
                    });
                }
                while let Some(joined) = set.join_next().await {
                    match joined {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            tracing::warn!(run_id = %run_id, "parallel channel speaker error: {error:#}");
                        }
                        Err(join_err) => {
                            tracing::warn!(run_id = %run_id, "parallel channel speaker task panicked: {join_err}");
                        }
                    }
                }
            }

            self.sink.on_run_updated(&channel_id, &run_id);
            if cancel_token.is_cancelled() {
                break;
            }
        }

        self.sink.on_run_updated(&channel_id, &run_id);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_and_finish_turn(
        &self,
        room: &ChannelRoom,
        run_id: &str,
        channel_id: &str,
        channel_title: &str,
        session_id: &str,
        run_goal: &str,
        mode: ChannelRunMode,
        plan: &SpeakerPlan,
        members: &[MemberProfile],
        member_names: &[String],
        prior: &[PriorSpeaker],
        turn: AgentTurnLedger,
        cancel_token: CancellationToken,
    ) -> Result<()> {
        let speaker = agent_registry::get(&self.storage, &turn.agent_id)?;
        let access = access_for_agent(&speaker);
        let workspace_dir = room.store().resolved_workspace_dir(channel_id)?;

        let turn_id = format!("user:{run_id}:{}", speaker.id);
        let assignment_index = match mode {
            ChannelRunMode::WorkThenReview
                if plan.agent_ids.first().is_some_and(|id| id == &speaker.id) =>
            {
                0
            }
            ChannelRunMode::WorkThenReview => 1,
            _ => 0,
        };
        let pending_user_input = if assignment_index == 0 && prior.is_empty() {
            Some(run_goal.to_string())
        } else {
            None
        };

        let event_reg = self
            .sink
            .begin_turn(channel_id, &speaker.id, &turn_id, pending_user_input);

        let _agent_lease = self
            .active_agent_runs
            .enter(
                speaker.id.clone(),
                turn_id.clone(),
                AgentRunLane::User,
                cancel_token.clone(),
            )
            .await;

        if cancel_token.is_cancelled() {
            return Ok(());
        }

        // Event-driven workspace lease acquisition (zero polling!).
        let was_contended = self.workspace_leases.is_contended(&workspace_dir, access);
        if was_contended {
            let _ = room.store().set_run_status(
                run_id,
                super::ChannelRunStatus::WaitingWorkspace,
                "",
            );
            self.sink.on_run_updated(channel_id, run_id);
        }
        let lease = match self
            .workspace_leases
            .acquire(&workspace_dir, access, &cancel_token)
            .await
        {
            Ok(lease) => {
                if was_contended {
                    let _ = room
                        .store()
                        .set_run_status(run_id, super::ChannelRunStatus::Running, "");
                    self.sink.on_run_updated(channel_id, run_id);
                }
                lease
            }
            Err(error) => {
                if cancel_token.is_cancelled() {
                    return Ok(());
                }
                let room_c = room.clone();
                let run_id_c = run_id.to_string();
                let agent_id_c = speaker.id.clone();
                let err_text = error.to_string();
                tokio::task::spawn_blocking(move || {
                    room_c.finish_speaker(
                        &run_id_c,
                        &agent_id_c,
                        SpeakerOutput::Fail { error: err_text },
                    )
                })
                .await??;
                return Ok(());
            }
        };

        let projected = room.project_run_with_access(run_id, &speaker.id, access.as_str())?;
        // Use explicit handoff objective if this turn was created by `handoff_to(...)`.
        let input = if !turn.objective.trim().is_empty() {
            format!(
                "Delegated task for you:\n{}\n\nOriginal room request (for context):\n{}",
                turn.objective.trim(),
                run_goal
            )
        } else {
            speaker_assignment(
                mode,
                &speaker.id,
                assignment_index,
                run_goal,
                prior,
                &projected.artifacts,
            )
            .objective
        };

        // Static KV-cache-safe role orchestration goes into system_prompt.
        let static_orchestration = static_channel_orchestration(
            mode,
            channel_title,
            &speaker.name,
            assignment_index,
            member_names,
            plan.optional_reply,
        );
        // Dynamic per-turn state (round progress + room board + rolling summary +
        // recalled memory + artifacts + user interjections) goes in trailing user input.
        let round_brief = dynamic_round_brief(prior);
        let trailing_context = match (
            projected.trailing_turn_context.trim(),
            round_brief.trim(),
        ) {
            ("", "") => None,
            (a, "") => Some(a.to_string()),
            ("", b) => Some(b.to_string()),
            (a, b) => Some(format!("{a}\n\n{b}")),
        };

        let channel_tool_ctx = ChannelToolContext::new(
            channel_id.to_string(),
            run_id.to_string(),
            speaker.id.clone(),
            speaker.name.clone(),
            members.to_vec(),
            room.clone(),
        )
        .with_allow_handoff(turn.depth < super::MAX_HANDOFF_DEPTH && members.len() > 1);

        let brain = (self.brain_provider)();
        let permission_config =
            agent_registry::build_permission_config(&speaker, &brain.config().permissions);
        let runner =
            CustomAgentRunner::new(self.storage.clone(), brain, self.session_manager.clone());

        let result = runner
            .run(CustomAgentInvocation {
                agent: speaker.clone(),
                input,
                session_id: session_id.to_string(),
                working_dir: Some(lease.cwd().to_string_lossy().into_owned()),
                workflow_run_id: None,
                trigger: "channel_turn".to_string(),
                permission_config,
                approval_resolver: event_reg.approval_resolver,
                cancel_token: cancel_token.clone(),
                event_tx: event_reg.event_tx,
                subagent_depth: 0,
                context_mode: CustomAgentContextMode::Projected,
                input_metadata: None,
                record_history: true,
                orchestration_context: Some(static_orchestration),
                swarm_context: None,
                channel_tool_context: if members.len() > 1 {
                    Some(channel_tool_ctx.clone())
                } else {
                    None
                },
                projected_messages: Some(projected.history),
                projected_system_context: Some(projected.trusted_system_context),
                projected_trailing_context: trailing_context,
            })
            .await;

        drop(lease);
        drop(event_reg._guard);

        if cancel_token.is_cancelled() {
            return Ok(());
        }

        let signals = channel_tool_ctx.snapshot_signals();
        let speaker_out = match result {
            Ok(result) => {
                let outcome = parse_turn_outcome(&result.output);
                let body = visible_turn_text(&result.output);
                if signals.passed && body.as_deref().map(str::trim).unwrap_or("").is_empty() {
                    SpeakerOutput::Pass
                } else if signals.passed && signals.handoffs.is_empty() {
                    // Explicit `pass_turn` call always wins even if model echoed filler.
                    SpeakerOutput::Pass
                } else {
                    match (outcome, body) {
                        (TurnOutcome::Silent | TurnOutcome::Verified, None) => SpeakerOutput::Pass,
                        (
                            TurnOutcome::Silent | TurnOutcome::Verified | TurnOutcome::Completed,
                            Some(text),
                        ) => SpeakerOutput::Reply {
                            text,
                            messages: result.messages,
                        },
                        (TurnOutcome::Completed, None) => {
                            if !signals.handoffs.is_empty() || signals.board_updated {
                                // Tool-only handoff/board update turn: keep room tidy without empty bubble.
                                SpeakerOutput::Pass
                            } else {
                                SpeakerOutput::Reply {
                                    text: String::new(),
                                    messages: result.messages,
                                }
                            }
                        }
                        (TurnOutcome::ChangesRequested, body) => SpeakerOutput::ChangesRequested {
                            text: body.unwrap_or_default(),
                            messages: result.messages,
                        },
                        (TurnOutcome::Blocked, body) => SpeakerOutput::Blocked {
                            text: body.unwrap_or_default(),
                            messages: result.messages,
                        },
                    }
                }
            }
            Err(error) => SpeakerOutput::Fail {
                error: error.to_string(),
            },
        };

        let room_c = room.clone();
        let run_id_c = run_id.to_string();
        let agent_id_c = speaker.id.clone();
        tokio::task::spawn_blocking(move || {
            room_c.finish_speaker(&run_id_c, &agent_id_c, speaker_out)
        })
        .await
        .map_err(|e| anyhow!("finish_speaker join failed: {e}"))??;
        Ok(())
    }
}

fn collect_prior_speakers(
    room: &ChannelRoom,
    storage: &Storage,
    run_id: &str,
) -> Result<Vec<PriorSpeaker>> {
    Ok(room
        .turns(run_id)?
        .into_iter()
        .filter(|item| {
            matches!(
                item.status,
                AgentTurnStatus::Completed | AgentTurnStatus::Passed
            )
        })
        .filter_map(|item| {
            agent_registry::get(storage, &item.agent_id)
                .ok()
                .map(|agent| PriorSpeaker {
                    agent_id: item.agent_id,
                    name: agent.name,
                    status: item.status.as_str().to_string(),
                })
        })
        .collect())
}
