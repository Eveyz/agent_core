//! Run lifecycle — main entry point, turn loop, command polling,
//! pause/resume, and approval resolution.

use std::time::Instant;

use crate::context::ContextEngine as Context;
use crate::runtime::command::{RunCommand, SteerEntry};
use crate::runtime::event::RunEvent;
use crate::runtime::intent::{UserIntent, learn_system_prompt};
use crate::runtime::state::RunState;
use crate::types::Message;

use super::{Run, RunError, TurnOutcome};

impl Run {
    // ── The main entry point ──────────────────────────────────────

    /// Run the execution loop. Consumes self.
    ///
    /// This is spawned as a tokio task by RunManager. It:
    /// 1. Waits for the `Start` command
    /// 2. Runs the turn loop
    /// 3. Handles cancel/pause/approval mid-loop
    /// 4. Cleans up all resources on exit
    pub async fn run(mut self, intent: UserIntent) {
        // Wait for Start command (or immediate cancellation via CancellationToken)
        loop {
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => {
                    self.cleanup_on_exit();
                    self.transition(RunState::Cancelled);
                    self.emit(RunEvent::RunCancelled {
                        reason: "cancelled before start".into(),
                    });
                    return;
                }
                cmd = self.cmd_rx.recv() => {
                    match cmd {
                        Some(RunCommand::Start) => break,
                        Some(RunCommand::Cancel) | None => {
                            self.cancel.cancel();
                            self.cleanup_on_exit();
                            self.transition(RunState::Cancelled);
                            self.emit(RunEvent::RunCancelled {
                                reason: "cancelled before start".into(),
                            });
                            return;
                        }
                        _ => { /* ignore other commands while Created */ }
                    }
                }
            }
        }

        // Acquire a workspace read/write lease before mutating files in a shared
        // project directory. Ask & Plan take Read (concurrent reads allowed);
        // Build takes Write (exclusive on canonical cwd). Isolated worktrees and
        // adhoc chats have unique cwds so they never contend with each other.
        let _workspace_lease = if let (Some(leases), Some(wd)) =
            (self.workspace_leases.clone(), self.working_dir.clone())
        {
            let wd_path = std::path::PathBuf::from(&wd);
            if wd_path.is_dir() {
                let access = match self.mode {
                    crate::mode::AgentMode::Build => crate::channel::WorkspaceAccess::Write,
                    crate::mode::AgentMode::Ask | crate::mode::AgentMode::Plan => {
                        crate::channel::WorkspaceAccess::Read
                    }
                };
                match leases.acquire(&wd_path, access, &self.cancel).await {
                    Ok(lease) => Some(lease),
                    Err(_) => {
                        self.cleanup_on_exit();
                        self.transition(RunState::Cancelled);
                        self.emit(RunEvent::RunCancelled {
                            reason: "cancelled while waiting for workspace lock".into(),
                        });
                        return;
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        self.emit(RunEvent::RunStarted);
        self.transition(RunState::Running);

        // Manual `/compact [focus]` — compact the in-memory model window and
        // persist its checkpoint without polluting `full_transcript`.
        if let UserIntent::Compact { focus } = &intent {
            self.refresh_context_segments().await;
            let outcome = self.manual_compact(focus.as_deref()).await;
            if self.cancel.is_cancelled() {
                self.cancel_and_cleanup().await;
                self.transition(RunState::Cancelled);
                self.emit(RunEvent::RunCancelled {
                    reason: "cancelled during compaction".into(),
                });
                return;
            }
            let final_text = if outcome.compacted {
                format!(
                    "Compacted context ({}): {} → {} tokens.",
                    outcome.strategy, outcome.tokens_before, outcome.tokens_after
                )
            } else {
                format!(
                    "Context is already compact ({} tokens); nothing to compact.",
                    outcome.tokens_after
                )
            };
            self.refresh_context_snapshot();
            self.cleanup_on_exit();
            self.transition(RunState::Completed);
            self.emit(RunEvent::RunCompleted { final_text });
            return;
        }

        let trigger_text = intent.trigger_text();
        let display_input = intent.display_text();
        let user_images = std::mem::take(&mut self.pending_user_images);
        self.append_conversation(
            Message::user_with_model(&display_input, &self.client.model.model_id)
                .with_images(user_images),
        );
        // save_session_snapshot refreshes the shared snapshots before it queues
        // persistence; avoid cloning and recounting the full transcript twice.
        self.save_session_snapshot();

        if let UserIntent::Learn { content } = &intent {
            self.append_conversation(Message::system(&learn_system_prompt(content.as_deref())));
        }

        // Store the user turn in long-term memory off the request-critical path.
        // The live model already has this message in its ContextEngine, and the
        // memory write is best-effort, so local embedding/SQLite work must not
        // delay the first provider request.
        if let Some(ref mem) = self.brain.memory {
            if self.brain.memory_mode() != crate::config::MemoryMode::Stateless {
                let mem = mem.clone();
                let user_input = trigger_text.clone();
                let session_id = self.session_id.clone();
                let reflection_daemon = self.brain.reflection_daemon.clone();
                let _memory_write = tokio::task::spawn_blocking(move || {
                    // Clone the model under the lock, then run inference without
                    // holding the shared MemoryManager lock.
                    let model = { mem.lock().embedding_model().cloned() };
                    let embedding =
                        model.map(|model| model.embed_single(&user_input).unwrap_or_default());
                    let m = mem.lock();
                    let memory_session_id = session_id.as_deref().unwrap_or_else(|| m.session_id());
                    let stored = m.store_conversation_for_session_precomputed(
                        memory_session_id,
                        "user",
                        &user_input,
                        embedding.as_deref(),
                    );
                    let reflected_session_id = memory_session_id.to_string();
                    drop(m);

                    if stored.is_ok() {
                        if let Some(daemon) = reflection_daemon {
                            daemon.notify_session(&reflected_session_id);
                        }
                    }
                });
            }
        }

        // Skill auto-trigger: check user message against skill triggers and @skill: tags
        let mut skill_misses: Vec<String> = Vec::new();
        if let Some(ref sm) = self.skill_manager {
            let mut mgr = sm.lock();
            let sid = self.session_id.as_deref();
            let matched_names: Vec<String> = mgr
                .check_triggers_for(sid, &trigger_text)
                .iter()
                .map(|s| s.name.clone())
                .collect();
            for name in matched_names {
                mgr.activate_for(sid, &name);
            }

            let (_activated, missing) = mgr.activate_mentions_in(sid, &trigger_text);
            skill_misses = missing;
        }
        for name in skill_misses {
            self.emit(RunEvent::Notice {
                code: "skill_not_found".to_string(),
                severity: "warning".to_string(),
                recoverable: true,
                message: format!(
                    "Skill '{name}' not found; use skill_list to see available skills."
                ),
            });
        }

        self.apply_startup_intent(&intent);

        // Run the loop
        let result = self.run_loop().await;

        // Refresh snapshot so callers (Agent wrapper) get final context.
        self.refresh_context_snapshot();

        match result {
            Ok(text) => {
                // Auto-session-summary: write a brief memory file
                self.write_session_memory(&text);

                // Emit cumulative cache metrics before final completion event.
                if self.cache_metrics.has_data() {
                    self.emit(RunEvent::CacheSummary {
                        total_turns: self.cache_metrics.total_turns,
                        total_hit_tokens: self.cache_metrics.total_hit_tokens,
                        total_miss_tokens: self.cache_metrics.total_miss_tokens,
                        turns_with_hits: self.cache_metrics.turns_with_hits,
                        cumulative_hit_rate: self.cache_metrics.cumulative_hit_rate,
                    });
                }

                // Close steering before publishing the terminal state. This
                // makes post-terminal rejection independent of the lagging
                // RunHandle state mirror.
                self.cleanup_on_exit();
                self.transition(RunState::Completed);
                self.emit(RunEvent::RunCompleted { final_text: text });
            }
            Err(RunError::Cancelled) => {
                self.cancel_and_cleanup().await;
                self.transition(RunState::Cancelled);
                self.emit(RunEvent::RunCancelled {
                    reason: "cancelled by user".into(),
                });
            }
            Err(RunError::Failed(e)) => {
                self.cleanup_on_exit();
                self.transition(RunState::Failed);
                self.emit(RunEvent::RunFailed { error: e });
            }
        }

        // Final cleanup (idempotent — already done if cancelled)
        self.cleanup_on_exit();
    }

    pub(super) async fn run_loop(&mut self) -> Result<String, RunError> {
        for turn_index in 0..self.max_iterations {
            // ── Hot-reload configs ─────────────────────────────────
            // Ensure the active run dynamically picks up config changes
            // (e.g. user changes permission level mid-conversation).
            self.permission_policy
                .update_from_config(&self.brain.config.permissions);

            // Re-render and update the tool catalog in context.
            // Cache the rendered string using the registry fingerprint to avoid
            // rebuilding every turn — only rebuild when tools or permissions change.
            let fp = self.registry.registry_fingerprint();
            let perm_mode = format!("{:?}", self.permission_policy.mode());
            let cache_key = format!("{perm_mode}|{fp}");
            let needs_rebuild = self
                .tool_catalog_cache
                .as_ref()
                .map_or(true, |(k, _)| k != &cache_key);
            if needs_rebuild {
                let tool_defs = self.registry.tool_definitions_arc();
                let danger_map = super::build_danger_map(&tool_defs, &self.permission_policy);
                let updated_catalog = Context::build_tool_catalog_string(&tool_defs, &danger_map);
                self.context.set_tool_catalog(&updated_catalog);
                self.tool_catalog_cache = Some((cache_key, updated_catalog));
            }

            // ── Poll commands (non-blocking) ───────────────────────
            self.poll_commands()?;
            self.inject_next_steer()?;

            if self.cancel.is_cancelled() {
                return Err(RunError::Cancelled);
            }

            if self.state == RunState::Paused {
                self.wait_for_resume().await?;
                if self.cancel.is_cancelled() {
                    return Err(RunError::Cancelled);
                }
            }

            self.steering.begin_turn();
            let turn_id = uuid::Uuid::new_v4().to_string();
            self.current_turn_id = Some(turn_id.clone());
            self.emit(RunEvent::TurnStarted { index: turn_index });
            self.hook_registry.lock().fire_turn_start(turn_index);

            match self.run_turn(turn_index).await {
                Ok(TurnOutcome::Final(text)) => {
                    let over_token_budget = self
                        .max_run_tokens
                        .is_some_and(|limit| self.run_tokens_used >= limit);
                    // Soft autopilot: block premature Final while Execute/Verify
                    // still has incomplete steps (goal-pinned or not), unless the
                    // per-run token budget is already exhausted or the model is
                    // repeating the exact/near-identical blocked prose output.
                    if !over_token_budget && self.should_block_premature_final() {
                        if self.execution.is_repeated_blocked_final(&text) {
                            tracing::warn!(
                                final_blocks = self.execution.final_blocks,
                                "model repeated blocked prose output; accepting Final to prevent repetition loop"
                            );
                        } else {
                            self.execution.note_final_blocked_text(&text);
                            self.goal_continue_nudges = self.goal_continue_nudges.saturating_add(1);
                            let step = self
                                .execution
                                .active_step_id
                                .clone()
                                .unwrap_or_else(|| "next pending".into());
                            let nudge = format!(
                                "[System] Execution phase is `{}` with incomplete step `{step}`. \
                                 Do NOT repeat or rewrite the text you already output above. \
                                 Call a tool now to advance step `{step}` (e.g., `write_file`/`edit`/`shell`), \
                                 or if step `{step}` is already satisfied by your response above, call `todo_update` \
                                 to mark step `{step}` as `completed`. Do not replan unless force=true.",
                                self.execution.phase
                            );
                            self.append_conversation(Message::system(&nudge));
                            let now = Instant::now();
                            self.last_turn_end_time = Some(now);
                            if let Some(ref sid) = self.session_id {
                                self.brain.record_turn_at(sid, now);
                            }
                            self.current_turn_id = None;
                            continue;
                        }
                    }
                    // Successful Final in Verify with all todos done → Done.
                    {
                        use crate::runtime::execution::ExecutionPhase;
                        let all_done = {
                            let todos = self.session_todos();
                            let list = todos.lock();
                            !list.items.is_empty()
                                && list
                                    .items
                                    .iter()
                                    .all(|i| i.status == crate::todo::TodoStatus::Completed)
                        };
                        if all_done && self.execution.phase == ExecutionPhase::Verify {
                            self.execution.mark_verified_done();
                        }
                    }
                    return Ok(text);
                }
                Ok(TurnOutcome::Continue) => {
                    if let Some(budget) = self.max_run_tokens
                        && self.run_tokens_used >= budget
                    {
                        let summary = super::build_token_budget_summary(
                            &self.context,
                            self.run_tokens_used,
                            budget,
                        );
                        self.emit(RunEvent::Notice {
                            code: "token_budget_exceeded".to_string(),
                            severity: "warning".to_string(),
                            recoverable: false,
                            message: summary.clone(),
                        });
                        return Err(RunError::Failed(summary));
                    }
                }
                Err(RunError::Cancelled) => return Err(RunError::Cancelled),
                Err(RunError::Failed(e)) => return Err(RunError::Failed(e)),
            }
            // /goal: emit GoalCompleted once all todos are done
            if let Some(ref goal) = self.goal {
                if !self.goal_completed {
                    let all_done = {
                        let todos = self.session_todos();
                        let list = todos.lock();
                        !list.items.is_empty()
                            && list
                                .items
                                .iter()
                                .all(|i| i.status == crate::todo::TodoStatus::Completed)
                    };
                    if all_done {
                        let goal_text = goal.clone();
                        self.goal_completed = true;
                        self.emit(RunEvent::GoalCompleted { goal: goal_text });
                    }
                }
            }

            // Turn ended — clear the active turn id and record timestamp.
            let now = Instant::now();
            self.last_turn_end_time = Some(now);
            if let Some(ref sid) = self.session_id {
                self.brain.record_turn_at(sid, now);
            }
            self.current_turn_id = None;
        }

        let summary = super::build_iteration_limit_summary(&self.context, self.max_iterations);
        Err(RunError::Failed(summary))
    }

    /// Non-blocking poll of the command channel.
    pub(super) fn poll_commands(&mut self) -> Result<(), RunError> {
        while let Ok(cmd) = self.cmd_rx.try_recv() {
            match cmd {
                RunCommand::Cancel => {
                    self.cancel.cancel();
                    return Err(RunError::Cancelled);
                }
                RunCommand::Pause => {
                    if self.state == RunState::Running {
                        self.transition(RunState::Paused);
                        self.emit(RunEvent::RunPaused);
                    }
                }
                RunCommand::Steer { steer_id, message } => {
                    self.enqueue_steer(steer_id, message);
                }
                RunCommand::CancelSteer { steer_id } => {
                    if self.steering.cancel_pending(&steer_id) {
                        self.emit(RunEvent::SteerCancelled {
                            steer_id,
                            reason: "Cancelled by user".to_string(),
                        });
                    }
                    // If not found, it was already injected — silent no-op.
                }
                RunCommand::Approve { prompt_id, choice } => {
                    self.resolve_approval(&prompt_id, choice);
                }
                RunCommand::Answer { prompt_id, answer } => {
                    self.resolve_input(&prompt_id, &answer);
                }
                RunCommand::FollowUp { message } => {
                    let mut skill_misses: Vec<String> = Vec::new();
                    if let Some(ref sm) = self.skill_manager {
                        let mut mgr = sm.lock();
                        let sid = self.session_id.as_deref();
                        let (_activated, missing) = mgr.activate_mentions_in(sid, &message);
                        skill_misses = missing;
                    }
                    for name in skill_misses {
                        self.emit(RunEvent::Notice {
                            code: "skill_not_found".to_string(),
                            severity: "warning".to_string(),
                            recoverable: true,
                            message: format!(
                                "Skill '{name}' not found; use skill_list to see available skills."
                            ),
                        });
                    }
                    self.follow_up_queue.push_back(Message::user(&message));
                }
                RunCommand::ClearQueues => {
                    self.steering.clear();
                    self.follow_up_queue.clear();
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Queue a steer message and notify the frontend.
    fn enqueue_steer(&mut self, steer_id: String, message: String) {
        let entry = SteerEntry {
            id: steer_id.clone(),
            message: RunCommand::steer_message(&message),
            raw_text: message.clone(),
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        };
        let steering = self.steering.clone();
        match steering.accept(entry, |queue_depth| {
            self.emit(RunEvent::SteerQueued {
                steer_id: steer_id.clone(),
                message: message.clone(),
                queue_depth,
            });
            Ok::<(), std::convert::Infallible>(())
        }) {
            Ok(_) => {}
            Err(_) => self.emit(RunEvent::SteerFailed {
                steer_id,
                error: "run no longer accepts steers".to_string(),
            }),
        }
    }

    /// Drain pending commands, then inject every steer accepted before the
    /// next model request.
    ///
    /// Called at turn boundaries so a steer that arrived mid-turn (still sitting
    /// in `cmd_rx`) is available for injection before the next LLM call —
    /// without waiting an extra full turn.
    ///
    /// Returns `true` if a steer was injected.
    pub(super) fn inject_next_steer(&mut self) -> Result<bool, RunError> {
        self.poll_commands()?;
        let entries = self.steering.drain();
        let injected = !entries.is_empty();
        for entry in entries {
            self.emit(RunEvent::SteerInjected {
                steer_id: entry.id.clone(),
                message: entry.raw_text.clone(),
            });
            // Activate @skill: mentions in steer text the same as initial input.
            let mut skill_misses: Vec<String> = Vec::new();
            if let Some(ref sm) = self.skill_manager {
                let mut mgr = sm.lock();
                let sid = self.session_id.as_deref();
                let (_activated, missing) = mgr.activate_mentions_in(sid, &entry.raw_text);
                skill_misses = missing;
            }
            for name in skill_misses {
                self.emit(RunEvent::Notice {
                    code: "skill_not_found".to_string(),
                    severity: "warning".to_string(),
                    recoverable: true,
                    message: format!(
                        "Skill '{name}' not found; use skill_list to see available skills."
                    ),
                });
            }
            self.append_conversation(entry.message);
        }
        Ok(injected)
    }

    /// Block until Resume or Cancel (via command channel or `CancellationToken`).
    pub(super) async fn wait_for_resume(&mut self) -> Result<(), RunError> {
        loop {
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => {
                    return Err(RunError::Cancelled);
                }
                cmd = self.cmd_rx.recv() => {
                    match cmd {
                        Some(RunCommand::Resume) => {
                            self.transition(RunState::Running);
                            self.emit(RunEvent::RunResumed);
                            return Ok(());
                        }
                        Some(RunCommand::Cancel) | None => {
                            self.cancel.cancel();
                            return Err(RunError::Cancelled);
                        }
                        Some(RunCommand::Steer { steer_id, message }) => {
                            self.enqueue_steer(steer_id, message);
                        }
                        Some(RunCommand::CancelSteer { steer_id }) => {
                            if self.steering.cancel_pending(&steer_id) {
                                self.emit(RunEvent::SteerCancelled {
                                    steer_id,
                                    reason: "Cancelled by user".to_string(),
                                });
                            }
                        }
                        Some(RunCommand::Approve { prompt_id, choice }) => {
                            self.resolve_approval(&prompt_id, choice);
                        }
                        Some(RunCommand::Answer { prompt_id, answer }) => {
                            self.resolve_input(&prompt_id, &answer);
                        }
                        Some(RunCommand::FollowUp { message }) => {
                            let mut skill_misses: Vec<String> = Vec::new();
                            if let Some(ref sm) = self.skill_manager {
                                let mut mgr = sm.lock();
                                let sid = self.session_id.as_deref();
                                let (_activated, missing) = mgr.activate_mentions_in(sid, &message);
                                skill_misses = missing;
                            }
                            for name in skill_misses {
                                self.emit(RunEvent::Notice {
                                    code: "skill_not_found".to_string(),
                                    severity: "warning".to_string(),
                                    recoverable: true,
                                    message: format!(
                                        "Skill '{name}' not found; use skill_list to see available skills."
                                    ),
                                });
                            }
                            self.follow_up_queue.push_back(Message::user(&message));
                        }
                        Some(RunCommand::ClearQueues) => {
                            self.steering.clear();
                            self.follow_up_queue.clear();
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    pub(super) fn resolve_approval(
        &mut self,
        prompt_id: &str,
        choice: crate::permission::ApprovalChoice,
    ) {
        // Try the per-Run resolver first (used when ToolOrchestrator has
        // approval_resolver set, which is the new default path).
        if self.approval_resolver.resolve(prompt_id, choice.clone()) {
            tracing::debug!(prompt_id, "approval resolved via per-Run resolver");
            self.emit(RunEvent::ApprovalResolved {
                prompt_id: prompt_id.to_string(),
                choice,
            });
            return;
        }
        tracing::debug!(prompt_id, "approval prompt not found");
    }

    pub(super) fn resolve_input(&mut self, prompt_id: &str, answer: &str) {
        let answers: crate::runtime::input::ClarificationAnswers = match serde_json::from_str(
            answer,
        ) {
            Ok(a) => a,
            Err(e) => {
                // Accept a bare `{ "q": ["a"] }` map as answers.
                match serde_json::from_str::<std::collections::HashMap<String, Vec<String>>>(answer)
                {
                    Ok(map) => crate::runtime::input::ClarificationAnswers { answers: map },
                    Err(_) => {
                        tracing::warn!(prompt_id, error = %e, "invalid clarification answer JSON");
                        return;
                    }
                }
            }
        };

        if self.input_resolver.resolve(prompt_id, answers.clone()) {
            self.emit(RunEvent::InputResolved {
                prompt_id: prompt_id.to_string(),
                answers,
            });
        } else {
            tracing::debug!(prompt_id, "clarification prompt not found");
        }
    }

    /// Whether a text-only Final should be rejected so the agent keeps working.
    /// Uses runtime ExecutionPhase (not only pinned goal).
    fn should_block_premature_final(&self) -> bool {
        // Ask/Plan are review/Q&A modes — never force-continue on leftover todos.
        if !matches!(self.mode, crate::mode::AgentMode::Build) {
            return false;
        }
        let list = self
            .brain
            .todo_lists
            .active_list(self.session_id.as_deref());
        if self.execution.should_block_final(&list) {
            return true;
        }
        // Legacy goal nudge: empty plan under an active goal still needs work.
        const MAX_NUDGES: u8 = 5;
        if self.goal.is_none() || self.goal_completed || self.goal_continue_nudges >= MAX_NUDGES {
            return false;
        }
        list.items.is_empty()
            || list
                .items
                .iter()
                .any(|i| i.status != crate::todo::TodoStatus::Completed)
    }

    fn apply_startup_intent(&mut self, intent: &UserIntent) {
        match intent {
            UserIntent::GoalClear => {
                self.goal = None;
                self.goal_completed = false;
                self.goal_continue_nudges = 0;
                self.brain
                    .todo_lists
                    .clear_session(self.session_id.as_deref().unwrap_or(""));
                self.emit(RunEvent::GoalCleared);
                self.emit_plans_updated();
            }
            UserIntent::Goal { text } => {
                self.goal = Some(text.clone());
                self.goal_completed = false;
                self.goal_continue_nudges = 0;
                self.brain
                    .todo_lists
                    .clear_session(self.session_id.as_deref().unwrap_or(""));
                self.emit(RunEvent::GoalSet { goal: text.clone() });
                self.emit_plans_updated();
            }
            other => {
                if !matches!(other, UserIntent::GoalClear) {
                    if let Some(g) = self.goal.clone() {
                        if !self.goal_completed {
                            self.emit(RunEvent::GoalSet { goal: g });
                        }
                    }
                }
                if intent.should_park_other_prompt_plan()
                    && self.brain.todo_lists.park_active_if_other_prompt(
                        self.session_id.as_deref(),
                        self.prompt_id.as_deref(),
                    )
                {
                    self.emit_plans_updated();
                }
                match other {
                    UserIntent::PlanPark => {
                        let _ = self
                            .brain
                            .todo_lists
                            .park_active(self.session_id.as_deref());
                        self.emit_plans_updated();
                        self.execution.set_resume_hint(
                            "Active plan parked. Answer the user; do not advance parked steps."
                                .to_string(),
                        );
                    }
                    UserIntent::PlanClear => {
                        self.brain
                            .todo_lists
                            .clear_session(self.session_id.as_deref().unwrap_or(""));
                        self.emit_plans_updated();
                        self.execution
                            .sync_from_todos(&crate::todo::TodoList::new());
                    }
                    UserIntent::PlanResume { .. } => {
                        use crate::todo::ResumeTarget;
                        match intent.resume_target().unwrap_or(ResumeTarget::Unspecified) {
                            ResumeTarget::PlanId(id) => {
                                match self
                                    .brain
                                    .todo_lists
                                    .activate(self.session_id.as_deref(), &id)
                                {
                                    Ok(()) => {
                                        let list = self
                                            .brain
                                            .todo_lists
                                            .active_list(self.session_id.as_deref());
                                        self.execution.sync_from_todos(&list);
                                        self.execution.set_resume_hint(
                                            "Plan resumed. Continue the NEXT incomplete step with tools."
                                                .to_string(),
                                        );
                                        self.emit_plans_updated();
                                    }
                                    Err(e) => {
                                        self.execution.set_resume_hint(format!(
                                            "Could not resume plan: {e}. Call ask_user or name the plan clearly."
                                        ));
                                    }
                                }
                            }
                            ResumeTarget::Title(title) => {
                                match self
                                    .brain
                                    .todo_lists
                                    .activate_by_title(self.session_id.as_deref(), &title)
                                {
                                    Ok(_) => {
                                        let list = self
                                            .brain
                                            .todo_lists
                                            .active_list(self.session_id.as_deref());
                                        self.execution.sync_from_todos(&list);
                                        self.execution.set_resume_hint(format!(
                                            "Plan \"{title}\" resumed. Continue the NEXT incomplete step with tools."
                                        ));
                                        self.emit_plans_updated();
                                    }
                                    Err(_) => self.apply_continue_resolution(),
                                }
                            }
                            ResumeTarget::Unspecified => self.apply_continue_resolution(),
                        }
                    }
                    UserIntent::BareContinue { .. } => {
                        if self
                            .brain
                            .todo_lists
                            .has_resumable_work(self.session_id.as_deref())
                        {
                            self.apply_bare_continue_ask();
                        }
                    }
                    UserIntent::Detour { .. } => {
                        let has_active_incomplete = self
                            .brain
                            .todo_lists
                            .with_active(self.session_id.as_deref(), |list| list.has_incomplete());
                        if has_active_incomplete {
                            let _ = self
                                .brain
                                .todo_lists
                                .park_active(self.session_id.as_deref());
                            self.emit_plans_updated();
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn apply_continue_resolution(&mut self) {
        use crate::mode::AgentMode;
        use crate::todo::ContinueResolution;

        // Ask/Plan must not be nudged toward todo tools.
        if matches!(self.mode, AgentMode::Ask | AgentMode::Plan) {
            let hint = match self.mode {
                AgentMode::Ask => {
                    "Continue answering with read-only tools if needed, then respond in text. \
                     File writes and checklist tools are unavailable in Ask mode."
                }
                AgentMode::Plan => {
                    "Continue research, then write or update `plan.md` via write_file for user review. \
                     Do not implement source changes in Plan mode."
                }
                AgentMode::Build => unreachable!(),
            };
            self.execution.set_resume_hint(hint.to_string());
            self.emit_plans_updated();
            return;
        }

        match self
            .brain
            .todo_lists
            .resolve_continue(self.session_id.as_deref())
        {
            ContinueResolution::NothingParked => {
                // Maybe already active — sync; else hint.
                let list = self
                    .brain
                    .todo_lists
                    .active_list(self.session_id.as_deref());
                if list.has_incomplete() {
                    self.execution.sync_from_todos(&list);
                    if let Some(id) = self.execution.active_step_id.clone() {
                        self.execution.set_resume_hint(format!(
                            "Resume active plan step {id}. Do not todo_write unless the plan is wrong."
                        ));
                    }
                } else {
                    self.execution.set_resume_hint(
                        "Nothing parked to resume. Ask what to work on, or todo_write a plan."
                            .to_string(),
                    );
                }
                self.emit_plans_updated();
            }
            ContinueResolution::Activated { title, .. } => {
                let list = self
                    .brain
                    .todo_lists
                    .active_list(self.session_id.as_deref());
                self.execution.sync_from_todos(&list);
                let step = self
                    .execution
                    .active_step_id
                    .clone()
                    .unwrap_or_else(|| "next".into());
                self.execution.set_resume_hint(format!(
                    "Resumed plan \"{title}\". Continue step {step} with tools; \
                     do NOT todo_write unless the plan is wrong."
                ));
                self.emit_plans_updated();
            }
            ContinueResolution::Choose(parked) => {
                let mut choices = String::from(
                    "Multiple parked plans. Call ask_user with ONE question listing these options \
                     (use plan ids as option ids). Default/latest is first:\n",
                );
                for (i, p) in parked.iter().enumerate() {
                    choices.push_str(&format!(
                        "  {}. id={} \"{}\" ({}/{})\n",
                        i + 1,
                        p.id,
                        p.title,
                        p.completed,
                        p.total
                    ));
                }
                choices.push_str(
                    "After the user picks, the runtime will activate via /plan resume <id> \
                     or you may tell them to click Resume in the UI. Do not invent todo ids.",
                );
                self.execution.set_resume_hint(choices);
                self.emit_plans_updated();
            }
        }
    }

    /// Bare "continue" with resumable work — force ask_user to avoid hijacking.
    fn apply_bare_continue_ask(&mut self) {
        use crate::mode::AgentMode;
        if matches!(self.mode, AgentMode::Ask | AgentMode::Plan) {
            self.apply_continue_resolution();
            return;
        }

        let latest = self
            .brain
            .todo_lists
            .latest_parked(self.session_id.as_deref());
        let active = self
            .brain
            .todo_lists
            .active_list(self.session_id.as_deref());
        let (label, progress) = if let Some(p) = latest {
            (p.title, format!("{}/{}", p.completed, p.total))
        } else if active.has_incomplete() {
            let (done, total) = active.progress_counts();
            let title = self
                .brain
                .todo_lists
                .snapshot(self.session_id.as_deref())
                .active_plan_title
                .unwrap_or_else(|| "current plan".into());
            (title, format!("{done}/{total}"))
        } else {
            self.execution.set_resume_hint(
                "Nothing to resume. Ask what to work on, or todo_write a plan.".to_string(),
            );
            return;
        };

        self.execution.set_resume_hint(format!(
            "The user said a bare \"continue\" which is ambiguous. Call ask_user with ONE question:\n\
             \"Continue executing the plan '{label}' ({progress}), or do something else?\"\n\
             Options:\n\
             - id=resume_plan label=\"Continue plan: {label} ({progress})\"\n\
             - id=not_plan label=\"Not the plan — follow my message as written\"\n\
             If they pick resume_plan, tell them to say /plan resume (or click Resume). \
             If not_plan, answer their message without advancing parked steps."
        ));
        self.emit_plans_updated();
    }
}
