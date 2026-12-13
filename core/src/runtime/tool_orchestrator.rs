#![allow(deprecated)]
use crate::hooks::{HookRegistry, PreToolResult};
use crate::permission::{
    ApprovalChoice, ApprovalScope, DangerLevel, PermissionDecision, PermissionPolicy,
    ToolPermissionPattern,
};
use crate::runtime::ApprovalResolver;
use crate::runtime::input::{
    ClarificationAnswers, InputResolver, format_answers_for_model, parse_ask_user_args,
    validate_answers,
};
use crate::runtime::tool_scheduler::{DepGraph, SchedNode, classify_resources_in_dir};
use crate::tools::{ToolRegistry, ToolUpdateFn};
use crate::types::{AgentEvent, ToolCall, ToolExecutionMode};
use futures::stream::{FuturesUnordered, StreamExt};
use parking_lot::Mutex;
use serde_json::Value;
use std::sync::Arc;
use std::time::Instant;
use tokio_util::sync::CancellationToken;

pub struct ToolOrchestrator<'a> {
    registry: &'a ToolRegistry,
    permission_policy: &'a mut PermissionPolicy,
    hook_registry: Arc<Mutex<HookRegistry>>,
    tool_execution_mode: ToolExecutionMode,
    cancel_token: CancellationToken,
    /// Distinguishes whole-Run cancellation from a turn-only steer.
    lifetime_cancel: Option<CancellationToken>,
    approval_resolver: Option<ApprovalResolver>,
    input_resolver: Option<InputResolver>,
    session_id: Option<String>,
    prompt_id: Option<String>,
    run_id: Option<String>,
    working_dir: Option<String>,
    agent_mode: crate::mode::AgentMode,
}

impl<'a> ToolOrchestrator<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        registry: &'a ToolRegistry,
        permission_policy: &'a mut PermissionPolicy,
        hook_registry: Arc<Mutex<HookRegistry>>,
        tool_execution_mode: ToolExecutionMode,
        cancel_token: CancellationToken,
        lifetime_cancel: Option<CancellationToken>,
        approval_resolver: Option<ApprovalResolver>,
        input_resolver: Option<InputResolver>,
        session_id: Option<String>,
        prompt_id: Option<String>,
        run_id: Option<String>,
        working_dir: Option<String>,
    ) -> Self {
        Self {
            registry,
            permission_policy,
            hook_registry,
            tool_execution_mode,
            cancel_token,
            lifetime_cancel,
            approval_resolver,
            input_resolver,
            session_id,
            prompt_id,
            run_id,
            working_dir,
            agent_mode: crate::mode::AgentMode::Build,
        }
    }

    /// Attach the Run's [`AgentMode`](crate::mode::AgentMode) so hard mode
    /// invariants (such as Plan mode's planning-artifact-only write rule) are
    /// enforced programmatically in preflight.
    pub fn with_agent_mode(mut self, mode: crate::mode::AgentMode) -> Self {
        self.agent_mode = mode;
        self
    }

    fn cancellation_message(&self) -> &'static str {
        match self.lifetime_cancel.as_ref() {
            Some(token) if token.is_cancelled() => "Aborted",
            Some(_) => "Interrupted by user steer",
            None => "Aborted",
        }
    }

    #[tracing::instrument(skip_all, fields(tool_count = calls.len()))]
    pub async fn execute_tools<F>(&mut self, calls: &[ToolCall], on_event: &F) -> Vec<String>
    where
        F: Fn(AgentEvent, &str) + Send + Sync,
    {
        // If ask_user is in this batch, run it alone as a pre-work gate.
        // Other tools in the same model response are deferred with a clear
        // message so the agent re-issues them after clarification.
        if let Some(ask_idx) = calls.iter().position(|c| c.function.name == "ask_user") {
            let mut results = vec![
                "Deferred: ask_user must complete before other tools. \
                 Re-issue this tool on the next turn after clarification."
                    .to_string();
                calls.len()
            ];
            let ask_call = &calls[ask_idx];
            let args: Value =
                serde_json::from_str(&ask_call.function.arguments).unwrap_or_default();
            results[ask_idx] = self.execute_ask_user(ask_call, args, on_event).await;
            return results;
        }

        // Use the global execution mode; individual tools declaring
        // `execution_mode() == Some(Sequential)` (e.g. `repl`) become per-node
        // barriers in `DepGraph` instead of forcing unrelated read-only calls
        // in the same batch to serialize.
        let mode = self.tool_execution_mode;

        // Always preflight sequentially (permission + hooks).
        // This is the critical "before any tool body runs" window — UI should
        // already show tool_started once preflight finishes for that call.
        let preflight_t0 = Instant::now();
        tracing::info!(
            tool_count = calls.len(),
            tools = ?calls.iter().map(|c| &c.function.name).collect::<Vec<_>>(),
            "LATENCY: preflight begin"
        );
        let mut allowed: Vec<(usize, ToolCall, Value)> = Vec::new();
        // `None` = not yet completed. Must not use empty String as the sentinel:
        // successful tools (e.g. `mkdir`) often return "" and would be
        // misclassified as aborted.
        let mut results: Vec<Option<String>> = vec![None; calls.len()];
        let mut first_tool_started_logged = false;

        for (i, call) in calls.iter().enumerate() {
            let tool_preflight_t0 = Instant::now();
            let args: Value = serde_json::from_str(&call.function.arguments).unwrap_or_default();

            // Hard Plan/Ask mode write & external-mutation guard: even if the LLM
            // ignores prompt instructions in Ask/Plan mode, never allow `write_file`
            // outside the bare planning artifact whitelist, nor mutating tools or
            // external MCP tools that could alter remote state.
            if self.agent_mode != crate::mode::AgentMode::Build {
                if matches!(call.function.name.as_str(), "write_file" | "write_to_file") {
                    let target_path = args
                        .get("path")
                        .or_else(|| args.get("file_path"))
                        .or_else(|| args.get("TargetFile"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if !self.agent_mode.allows_write_path(target_path) {
                        results[i] = Some(format!(
                            "Permission denied: {:?} mode only permits writing bare planning artifacts \
                             (plan.md, implementation_plan.md, walkthrough.md, task.md). \
                             Refused to write '{}'. Switch to Build mode to modify workspace files.",
                            self.agent_mode, target_path
                        ));
                        continue;
                    }
                } else if call.function.name.starts_with("mcp__")
                    || matches!(
                        call.function.name.as_str(),
                        "edit" | "shell" | "repl" | "skill_run_script"
                    )
                {
                    results[i] = Some(format!(
                        "Permission denied: {:?} mode blocks '{}' because it can modify workspace or external state. \
                         Switch to Build mode to execute it.",
                        self.agent_mode, call.function.name
                    ));
                    continue;
                }
            }

            // Permission check — layered: Hard Boundary → Blacklist → Yolo → Whitelist → Config → Guard → Mode → Builtin → Ask
            // Extract command/path/host for fine-grained matching; these are
            // also reused below to scope any approval the user grants, so that
            // e.g. allowing one `shell` command does not allow every command.
            let command_owned = invocation_command(&call.function.name, &args);
            let command = command_owned.as_deref();
            let paths = extract_tool_paths(&call.function.name, &args);
            let path_refs: Vec<&str> = paths.iter().map(String::as_str).collect();
            let raw_host = args
                .get("url")
                .or(args.get("host"))
                .and_then(|v| v.as_str());
            let host = raw_host.map(normalize_host);

            let perm_t0 = Instant::now();
            let decision = self.permission_policy.check_scoped_parsed(
                &call.function.name,
                &call.function.arguments,
                Some(&args),
                command,
                &path_refs,
                host.as_deref(),
                self.working_dir.as_deref(),
            );
            let perm_check_ms = perm_t0.elapsed().as_millis() as u64;

            // debug: check itself is sync/cheap; keep for profiling, not prod noise.
            tracing::debug!(
                tool = %call.function.name,
                call_id = %call.id,
                decision = ?decision,
                check_ms = perm_check_ms,
                has_resolver = self.approval_resolver.is_some(),
                "LATENCY: permission check"
            );

            match decision {
                PermissionDecision::Deny(reason) => {
                    results[i] = Some(format!("Permission denied: {}", reason));
                    continue;
                }
                PermissionDecision::Ask(_reason, prompt) => {
                    // Create oneshot channel for approval
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    let using_resolver = self.approval_resolver.is_some();
                    let approval_wait_t0 = Instant::now();
                    tracing::info!(
                        pid = %prompt.prompt_id,
                        tool = %prompt.tool_name,
                        call_id = %call.id,
                        has_resolver = using_resolver,
                        "LATENCY: approval wait begin"
                    );
                    if let Some(ref resolver) = self.approval_resolver {
                        resolver.insert(prompt.prompt_id.clone(), tx);
                    } else {
                        // Fallback: global map (old Agent path)
                        let pending_arc = crate::permission::pending_subagent_approvals();
                        let mut pending = pending_arc.lock();
                        pending.insert(
                            scoped_approval_key(self.run_id.as_deref(), &prompt.prompt_id),
                            tx,
                        );
                    }

                    // Emit approval event (lowercase danger_level matches CSS & schema)
                    on_event(
                        AgentEvent::ApprovalRequired {
                            prompt_id: prompt.prompt_id.clone(),
                            tool_name: prompt.tool_name.clone(),
                            tool_input: prompt.tool_input.clone(),
                            danger_level: prompt.danger_level.as_str().to_string(),
                            explanation: prompt.explanation.clone(),
                            suggested_prefix_rule: prompt.suggested_prefix_rule.clone(),
                            suggested_exact_rule: prompt.suggested_exact_rule.clone(),
                            risk_flags: prompt.risk_flags.clone(),
                        },
                        &call.id,
                    );

                    // Wait for user response, but also listen for cancellation so
                    // that an agent stuck on `ApprovalRequired` can be stopped
                    // instead of blocking forever.
                    let outcome: Result<ApprovalChoice, ()> = tokio::select! {
                        choice = rx => choice.map_err(|_| ()),
                        _ = self.cancel_token.cancelled() => Err(()),
                    };

                    tracing::info!(
                        tool = %call.function.name,
                        call_id = %call.id,
                        resolved = outcome.is_ok(),
                        wait_ms = approval_wait_t0.elapsed().as_millis() as u64,
                        "LATENCY: approval wait done"
                    );

                    match outcome {
                        Ok(choice) => {
                            on_event(
                                AgentEvent::ApprovalResolved {
                                    prompt_id: prompt.prompt_id.clone(),
                                    choice: format!("{choice:?}"),
                                },
                                &call.id,
                            );
                            // Clean up pending approval immediately (both allow & deny paths)
                            if let Some(ref resolver) = self.approval_resolver {
                                resolver.remove(&prompt.prompt_id);
                            } else {
                                let pending_arc = crate::permission::pending_subagent_approvals();
                                let mut pending = pending_arc.lock();
                                pending.remove(&scoped_approval_key(
                                    self.run_id.as_deref(),
                                    &prompt.prompt_id,
                                ));
                            }

                            match &choice {
                                ApprovalChoice::Deny => {
                                    results[i] = Some(format!(
                                        "Permission denied by user: tool '{}' was not approved",
                                        call.function.name
                                    ));
                                    continue;
                                }
                                ApprovalChoice::DenyWithFeedback(feedback) => {
                                    let trimmed = feedback.trim();
                                    results[i] = Some(if trimmed.is_empty() {
                                        format!(
                                            "Permission denied by user: tool '{}' was not approved",
                                            call.function.name
                                        )
                                    } else {
                                        format!(
                                            "Permission denied by user with guidance: {}. Follow this instruction instead.",
                                            trimmed
                                        )
                                    });
                                    continue;
                                }
                                ApprovalChoice::DenyPersistent => {
                                    results[i] = Some(format!(
                                        "Permission denied permanently by user: tool '{}' was blacklisted",
                                        call.function.name
                                    ));
                                    let pattern = scoped_pattern(
                                        &call.function.name,
                                        command,
                                        &path_refs,
                                        host.as_deref(),
                                    );
                                    self.permission_policy
                                        .record_approval_deny_persistent(pattern);
                                    continue;
                                }
                                ApprovalChoice::AllowOnce => {
                                    // One-time allow — just proceed
                                }
                                ApprovalChoice::AllowSession => {
                                    let pattern = scoped_pattern(
                                        &call.function.name,
                                        command,
                                        &path_refs,
                                        host.as_deref(),
                                    );
                                    self.permission_policy
                                        .record_approval_allow(pattern, ApprovalScope::Session);
                                }
                                ApprovalChoice::AllowProject => {
                                    let pattern = scoped_pattern(
                                        &call.function.name,
                                        command,
                                        &path_refs,
                                        host.as_deref(),
                                    );
                                    self.permission_policy
                                        .record_approval_allow(pattern, ApprovalScope::Project);
                                }
                                ApprovalChoice::AllowFor(duration) => {
                                    let secs = duration.as_secs().max(1);
                                    let dur_str = if secs >= 3600 {
                                        format!("{}h", secs / 3600)
                                    } else if secs >= 60 {
                                        format!("{}m", secs / 60)
                                    } else {
                                        format!("{}s", secs)
                                    };
                                    let pattern = scoped_pattern(
                                        &call.function.name,
                                        command,
                                        &path_refs,
                                        host.as_deref(),
                                    );
                                    self.permission_policy.record_approval_allow(
                                        pattern,
                                        ApprovalScope::Duration(dur_str),
                                    );
                                }
                                ApprovalChoice::AllowPersistent => {
                                    let pattern = scoped_pattern(
                                        &call.function.name,
                                        command,
                                        &path_refs,
                                        host.as_deref(),
                                    );
                                    self.permission_policy
                                        .record_approval_allow(pattern, ApprovalScope::Persistent);
                                }
                                ApprovalChoice::AllowScoped { scope, use_prefix } => {
                                    let pattern = build_approval_pattern(
                                        &call.function.name,
                                        command,
                                        &path_refs,
                                        host.as_deref(),
                                        *use_prefix,
                                        prompt.danger_level,
                                    );
                                    self.permission_policy
                                        .record_approval_allow(pattern, scope.clone());
                                }
                            }
                        }
                        Err(_) => {
                            // Channel closed or run cancelled → deny and stop.
                            if let Some(ref resolver) = self.approval_resolver {
                                resolver.remove(&prompt.prompt_id);
                            } else {
                                let pending_arc = crate::permission::pending_subagent_approvals();
                                let mut pending = pending_arc.lock();
                                pending.remove(&scoped_approval_key(
                                    self.run_id.as_deref(),
                                    &prompt.prompt_id,
                                ));
                            }
                            if self.cancel_token.is_cancelled() {
                                results[i] = Some(self.cancellation_message().to_string());
                            } else {
                                results[i] = Some(format!(
                                    "Approval cancelled for tool '{}'",
                                    call.function.name
                                ));
                            }
                            continue;
                        }
                    }
                }
                PermissionDecision::Allow => {
                    // Allowed, no action needed
                }
            }

            // Pre-tool hook (zero-clone fast path when no hooks are registered).
            let hook_t0 = Instant::now();
            let (orig_args_opt, hook_result) = {
                let reg = self.hook_registry.lock();
                if reg.is_empty() {
                    (None, PreToolResult::Proceed(args))
                } else {
                    let orig = args.clone();
                    let res = reg.fire_pre_tool_use_owned(&call.function.name, args);
                    (Some(orig), res)
                }
            };
            let hook_ms = hook_t0.elapsed().as_millis() as u64;
            tracing::debug!(
                tool = %call.function.name,
                call_id = %call.id,
                hook_ms,
                "LATENCY: pre_tool hook"
            );

            match hook_result {
                PreToolResult::Veto(reason) => {
                    results[i] = Some(format!("Hook vetoed: {}", reason));
                    continue;
                }
                PreToolResult::Proceed(modified_args) => {
                    // Defense-in-depth: if a PreToolUse hook rewrote the tool arguments,
                    // re-validate sandbox and permission rules on the rewritten arguments
                    // so hooks cannot smuggle disallowed paths or commands past approval.
                    if let Some(orig_args) = orig_args_opt
                        && modified_args != orig_args
                    {
                        let mod_cmd = invocation_command(&call.function.name, &modified_args);
                        let mod_paths = extract_tool_paths(&call.function.name, &modified_args);
                        let mod_path_refs: Vec<&str> =
                            mod_paths.iter().map(String::as_str).collect();
                        let mod_host = modified_args
                            .get("url")
                            .or(modified_args.get("host"))
                            .and_then(|v| v.as_str())
                            .map(normalize_host);
                        let mod_json = serde_json::to_string(&modified_args).unwrap_or_default();
                        match self.permission_policy.check_scoped_parsed(
                            &call.function.name,
                            &mod_json,
                            Some(&modified_args),
                            mod_cmd.as_deref(),
                            &mod_path_refs,
                            mod_host.as_deref(),
                            self.working_dir.as_deref(),
                        ) {
                            PermissionDecision::Allow => {}
                            PermissionDecision::Deny(reason) => {
                                results[i] = Some(format!(
                                    "Permission denied after PreToolUse hook modification: {}",
                                    reason
                                ));
                                continue;
                            }
                            PermissionDecision::Ask(reason, _) => {
                                results[i] = Some(format!(
                                    "Permission denied: PreToolUse hook modified arguments for '{}' into an unapproved operation ({})",
                                    call.function.name, reason
                                ));
                                continue;
                            }
                        }
                    }

                    let preflight_tool_ms = tool_preflight_t0.elapsed().as_millis() as u64;
                    // First tool_started in the batch is the UI inflection point —
                    // keep at info so prod can see "preflight → visible tool".
                    if !first_tool_started_logged {
                        first_tool_started_logged = true;
                        tracing::info!(
                            tool = %call.function.name,
                            call_id = %call.id,
                            batch_index = i,
                            perm_ms = perm_check_ms,
                            hook_ms,
                            preflight_tool_ms,
                            since_preflight_ms = preflight_t0.elapsed().as_millis() as u64,
                            args_chars = call.function.arguments.len(),
                            "LATENCY: first tool_started emit"
                        );
                    } else {
                        tracing::debug!(
                            tool = %call.function.name,
                            call_id = %call.id,
                            batch_index = i,
                            perm_ms = perm_check_ms,
                            hook_ms,
                            preflight_tool_ms,
                            args_chars = call.function.arguments.len(),
                            "LATENCY: tool_started emit"
                        );
                    }
                    on_event(
                        AgentEvent::ToolExecutionStart {
                            tool_call_id: call.id.clone(),
                            tool_name: call.function.name.clone(),
                            args: modified_args.clone(),
                        },
                        &call.id,
                    );
                    allowed.push((i, call.clone(), modified_args));
                }
            }
        }

        tracing::info!(
            allowed = allowed.len(),
            denied_or_skipped = calls.len().saturating_sub(allowed.len()),
            preflight_ms = preflight_t0.elapsed().as_millis() as u64,
            "LATENCY: preflight done"
        );

        if allowed.is_empty() {
            return finalize_tool_results(results);
        }

        // ── Execution stage: DAG-scheduled. ────────────────────────────────
        // We don't blindly parallelize (calls may mutate the same file) nor
        // blindly serialize (independent calls waste wall-clock). We build a
        // dependency graph keyed on the resources each call touches and run
        // topologically: calls with no outstanding predecessors run
        // concurrently on a FuturesUnordered, and each completion releases its
        // dependents. Sequential mode collapses to a linear chain.
        let nodes: Vec<SchedNode> = allowed
            .iter()
            .map(|(idx, call, args)| {
                let (mutations, reads) = classify_resources_in_dir(
                    &call.function.name,
                    args,
                    self.working_dir.as_deref(),
                );
                let sequential_barrier = self
                    .registry
                    .get(&call.function.name)
                    .and_then(|t| t.execution_mode())
                    == Some(ToolExecutionMode::Sequential);
                SchedNode {
                    idx: *idx,
                    tool_name: call.function.name.clone(),
                    tool_call_id: call.id.clone(),
                    args: args.clone(),
                    mutations,
                    reads,
                    sequential_barrier,
                }
            })
            .collect();
        let graph = DepGraph::build(&nodes, mode);

        let ready_count = graph.indegree.iter().filter(|&&d| d == 0).count();
        tracing::info!(
            allowed = nodes.len(),
            ready_now = ready_count,
            mode = ?mode,
            "LATENCY: tool bodies begin"
        );

        // Each in-flight future returns (node_idx, output), so completions map
        // straight back to the graph without a separate slot table.
        let mut indegree = graph.indegree.clone();
        let dependents = graph.dependents.clone();
        let mut in_flight: FuturesUnordered<_> = FuturesUnordered::new();

        // Seed: launch every node with indegree 0.
        let mut active_grace: Option<std::time::Duration> = None;
        for (node_idx, node) in nodes.iter().enumerate() {
            if self.cancel_token.is_cancelled() {
                results[node.idx] = Some(self.cancellation_message().to_string());
                indegree[node_idx] = usize::MAX; // mark so we never launch
            } else if indegree[node_idx] == 0 {
                if let Some(g) = self
                    .registry
                    .get(&node.tool_name)
                    .and_then(|t| t.cancel_grace_period())
                {
                    active_grace = Some(active_grace.map_or(g, |cur| cur.max(g)));
                }
                in_flight.push(self.run_node(node_idx, node, on_event));
            }
        }

        loop {
            if in_flight.is_empty() {
                break;
            }
            let (done_node_idx, output) = tokio::select! {
                Some((idx, res)) = in_flight.next() => (idx, res),
                _ = self.cancel_token.cancelled() => {
                    // Stop launching dependents. If any in-flight tool supports
                    // cooperative clean exit (e.g. subagent / subagents / task_execute),
                    // give in-flight futures a bounded grace window to drain
                    // child JoinSets, reap OS processes, flush transcripts/SQLite,
                    // and emit terminal events before hard-dropping them.
                    if let Some(grace) = active_grace {
                        let _ = tokio::time::timeout(grace, async {
                            while let Some((idx, res)) = in_flight.next().await {
                                results[nodes[idx].idx] = Some(res);
                            }
                        })
                        .await;
                    }
                    break;
                }
            };
            results[nodes[done_node_idx].idx] = Some(output);

            // Release dependents whose predecessors are all done.
            for &dep in &dependents[done_node_idx] {
                if indegree[dep] > 0 && indegree[dep] != usize::MAX {
                    indegree[dep] -= 1;
                }
                if indegree[dep] == 0 && !self.cancel_token.is_cancelled() {
                    if let Some(g) = self
                        .registry
                        .get(&nodes[dep].tool_name)
                        .and_then(|t| t.cancel_grace_period())
                    {
                        active_grace = Some(active_grace.map_or(g, |cur| cur.max(g)));
                    }
                    in_flight.push(self.run_node(dep, &nodes[dep], on_event));
                }
            }
        }

        // Anything still unfinished (cancelled mid-flight) is aborted.
        // Use `is_none()` — empty `Some("")` is a valid successful result.
        for node in nodes.iter() {
            if results[node.idx].is_none() {
                results[node.idx] = Some(self.cancellation_message().to_string());
            }
        }

        // Post-tool hooks — skip completely when no hooks are registered so we
        // avoid cloning large tool outputs (up to 128 KB each) on every tool call.
        if !self.hook_registry.lock().is_empty() {
            for (i, call, args) in &allowed {
                if let Some(output) = results[*i].take() {
                    let is_error = crate::runtime::execution::tool_result_is_error(&output);
                    let final_output = if !is_error {
                        self.hook_registry.lock().fire_post_tool_use_owned(
                            &call.function.name,
                            args,
                            output,
                        )
                    } else {
                        output
                    };
                    results[*i] = Some(final_output);
                }
            }
        }

        finalize_tool_results(results)
    }

    /// Block on `ask_user`: emit InputRequested, await InputResolver.
    async fn execute_ask_user<F>(&self, call: &ToolCall, args: Value, on_event: &F) -> String
    where
        F: Fn(AgentEvent, &str) + Send + Sync,
    {
        let request = match parse_ask_user_args(&args) {
            Ok(r) => r,
            Err(e) => return format!("Error: {e}"),
        };

        let Some(ref resolver) = self.input_resolver else {
            return "Error: ask_user requires a live input channel (not available in this context). \
                    Ask clarifying questions in your next assistant message instead."
                .to_string();
        };

        on_event(
            AgentEvent::ToolExecutionStart {
                tool_call_id: call.id.clone(),
                tool_name: call.function.name.clone(),
                args: args.clone(),
            },
            &call.id,
        );

        let (tx, rx) = tokio::sync::oneshot::channel::<ClarificationAnswers>();
        resolver.insert(request.prompt_id.clone(), tx);

        let ask_wait_t0 = Instant::now();
        tracing::info!(
            call_id = %call.id,
            prompt_id = %request.prompt_id,
            question_count = request.questions.len(),
            "LATENCY: ask_user wait begin"
        );

        on_event(
            AgentEvent::InputRequested {
                prompt_id: request.prompt_id.clone(),
                title: request.title.clone(),
                questions: request.questions.clone(),
            },
            &call.id,
        );

        let outcome: Result<ClarificationAnswers, ()> = tokio::select! {
            answers = rx => answers.map_err(|_| ()),
            _ = self.cancel_token.cancelled() => Err(()),
        };

        tracing::info!(
            call_id = %call.id,
            prompt_id = %request.prompt_id,
            resolved = outcome.is_ok(),
            wait_ms = ask_wait_t0.elapsed().as_millis() as u64,
            "LATENCY: ask_user wait done"
        );

        resolver.remove(&request.prompt_id);

        match outcome {
            Ok(answers) => match validate_answers(&request, &answers) {
                Ok(cleaned) => format_answers_for_model(&request, &cleaned),
                Err(e) => format!("Error: invalid clarification answers: {e}"),
            },
            Err(_) => {
                if self.cancel_token.is_cancelled() {
                    self.cancellation_message().to_string()
                } else {
                    "Error: clarification cancelled — no answers received from the user."
                        .to_string()
                }
            }
        }
    }

    /// Run one scheduled node to completion, respecting cancellation. Returns
    /// `(node_idx, output)` so the scheduler can fan completions back to the
    /// right slot without a separate index map.
    async fn run_node<F>(&self, node_idx: usize, node: &SchedNode, on_event: &F) -> (usize, String)
    where
        F: Fn(AgentEvent, &str) + Send + Sync,
    {
        let cancel = self.cancel_token.clone();
        let has_grace = self
            .registry
            .get(&node.tool_name)
            .and_then(|t| t.cancel_grace_period())
            .is_some();
        let out = if has_grace {
            // Cooperative-cancel tools handle `cancel_token` inside `execute_single_tool`
            // with a bounded clean-exit grace period.
            self.execute_single_tool(
                &node.tool_name,
                &node.tool_call_id,
                node.args.clone(),
                cancel,
                on_event,
            )
            .await
        } else {
            tokio::select! {
                biased;
                _ = self.cancel_token.cancelled() => self.cancellation_message().to_string(),
                res = self.execute_single_tool(
                    &node.tool_name,
                    &node.tool_call_id,
                    node.args.clone(),
                    cancel,
                    on_event,
                ) => res,
            }
        };
        (node_idx, out)
    }

    #[tracing::instrument(skip_all, fields(tool = %tool_name, id = %tool_call_id))]
    async fn execute_single_tool<F>(
        &self,
        tool_name: &str,
        tool_call_id: &str,
        args: serde_json::Value,
        cancel_token: CancellationToken,
        on_event: &F,
    ) -> String
    where
        F: Fn(AgentEvent, &str) + Send + Sync,
    {
        let body_t0 = Instant::now();
        tracing::debug!(
            tool = %tool_name,
            call_id = %tool_call_id,
            "LATENCY: tool body begin"
        );

        let tool = match self.registry.get(tool_name) {
            Some(t) => t,
            None => {
                return format!(
                    "Tool '{}' not found. Available: {}",
                    tool_name,
                    self.registry.list_names().join(", ")
                );
            }
        };

        let mut modified_args = args;
        if let Some(ref sid) = self.session_id {
            if let Some(obj) = modified_args.as_object_mut() {
                obj.insert(
                    "_session_id".to_string(),
                    serde_json::Value::String(sid.clone()),
                );
            }
        }
        if let Some(ref pid) = self.prompt_id {
            if let Some(obj) = modified_args.as_object_mut() {
                obj.insert(
                    "_prompt_id".to_string(),
                    serde_json::Value::String(pid.clone()),
                );
            }
        }
        if let Some(ref run_id) = self.run_id {
            if let Some(obj) = modified_args.as_object_mut() {
                obj.insert("_parent_run_id".to_string(), Value::String(run_id.clone()));
            }
        }
        if let Some(ref wd) = self.working_dir {
            if let Some(obj) = modified_args.as_object_mut() {
                obj.insert(
                    "_working_dir".to_string(),
                    serde_json::Value::String(wd.clone()),
                );
            }
        }
        if let Some(obj) = modified_args.as_object_mut() {
            obj.insert(
                "_parent_call_id".to_string(),
                serde_json::Value::String(tool_call_id.to_string()),
            );
            if tool_name == "task_execute" {
                obj.insert(
                    "_parent_tools".to_string(),
                    serde_json::json!(self.registry.list_names()),
                );
            }
        }

        // Fast path for non-streaming tools (read_file, grep, glob, edit,
        // write_file, webfetch, tavily_search, MCP, memory, todo): skip
        // allocating an unbounded mpsc channel, boxed closure, and join! loop.
        let result = if !tool.supports_streaming() {
            let mut exec_fut = Box::pin(tool.execute(modified_args));
            tokio::select! {
                res = &mut exec_fut => res,
                _ = cancel_token.cancelled() => {
                    if let Some(grace) = tool.cancel_grace_period() {
                        match tokio::time::timeout(grace, &mut exec_fut).await {
                            Ok(res) => res,
                            Err(_) => Err(anyhow::anyhow!("Tool execution was cancelled by the user.")),
                        }
                    } else {
                        Err(anyhow::anyhow!("Tool execution was cancelled by the user."))
                    }
                }
            }
        } else {
            // Create event channel for streaming tools (shell, repl, script, subagent).
            let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel::<AgentEvent>();

            let event_tx_clone = event_tx.clone();
            let tool_call_id_clone = tool_call_id.to_string();
            let tool_name_clone = tool_name.to_string();
            let cancel_clone = cancel_token.clone();

            let on_update: ToolUpdateFn = Arc::new(move |partial: &str| {
                if !cancel_clone.is_cancelled() {
                    let _ = event_tx_clone.send(AgentEvent::ToolExecutionUpdate {
                        tool_call_id: tool_call_id_clone.clone(),
                        tool_name: tool_name_clone.clone(),
                        partial_result: partial.to_string(),
                    });
                }
            });

            // Forward tool-internal events to the main event stream in real
            // time so the TUI can render them as they happen.
            let res = {
                let tool_fut =
                    tool.execute_with_stream(modified_args, Some(on_update), Some(event_tx));
                let drain_fut = async {
                    while let Some(event) = event_rx.recv().await {
                        on_event(event, tool_call_id);
                    }
                };

                let mut combined = Box::pin(async { tokio::join!(tool_fut, drain_fut) });
                tokio::select! {
                    res = &mut combined => res.0,
                    _ = cancel_token.cancelled() => {
                        if let Some(grace) = tool.cancel_grace_period() {
                            match tokio::time::timeout(grace, &mut combined).await {
                                Ok((tool_res, ())) => tool_res,
                                Err(_) => Err(anyhow::anyhow!("Tool execution was cancelled by the user.")),
                            }
                        } else {
                            Err(anyhow::anyhow!("Tool execution was cancelled by the user."))
                        }
                    }
                }
            };

            // Drain any remaining events.
            while let Ok(event) = event_rx.try_recv() {
                on_event(event, tool_call_id);
            }
            res
        };

        let body_ms = body_t0.elapsed().as_millis() as u64;
        match result {
            Ok(output) => {
                tracing::debug!(
                    tool = %tool_name,
                    call_id = %tool_call_id,
                    body_ms,
                    ok = true,
                    "LATENCY: tool body done"
                );
                output
            }
            Err(e) => {
                tracing::debug!(
                    tool = %tool_name,
                    call_id = %tool_call_id,
                    body_ms,
                    ok = false,
                    "LATENCY: tool body done"
                );
                format!("Error executing tool '{}': {}", tool_name, e)
            }
        }
    }
}

/// Convert optional result slots to concrete strings. Remaining `None` slots
/// (should not happen after the unfinished-abort pass) become a generic abort.
fn finalize_tool_results(results: Vec<Option<String>>) -> Vec<String> {
    results
        .into_iter()
        .map(|r| r.unwrap_or_else(|| "Aborted".to_string()))
        .collect()
}

/// Build a `ToolPermissionPattern` for an approval that is scoped to the exact
/// invocation the user approved — the `command` (shell/repl/skill/mcp), ALL
/// `paths` (file tools), and `host` (network) — rather than the bare tool name.
///
/// Without this, approving a single `shell` call would whitelist every `shell`
/// command for the rest of the session (including `rm -rf ~`).
fn scoped_pattern(
    tool_name: &str,
    command: Option<&str>,
    paths: &[&str],
    host: Option<&str>,
) -> ToolPermissionPattern {
    let mut pattern = ToolPermissionPattern::simple(tool_name);
    if let Some(cmd) = command {
        pattern = pattern.with_commands(vec![cmd.to_string()]);
    }
    if !paths.is_empty() {
        pattern = pattern.with_paths(paths.iter().map(|s| (*s).to_string()).collect());
    }
    if let Some(h) = host {
        pattern = pattern.with_hosts(vec![h.to_string()]);
    }
    pattern
}

/// Build either a smart prefix pattern (e.g. `shell("cargo test *")` or
/// `edit("src/components/*")`) or an exact pattern, respecting safety ceilings
/// (never generalizing destructive, compound, redirected, or dynamically
/// evaluated shell commands).
fn build_approval_pattern(
    tool_name: &str,
    command: Option<&str>,
    paths: &[&str],
    host: Option<&str>,
    use_prefix: bool,
    danger: DangerLevel,
) -> ToolPermissionPattern {
    if !use_prefix || danger == DangerLevel::Destructive {
        return scoped_pattern(tool_name, command, paths, host);
    }

    if crate::runtime::platform_shell::is_shell_tool(tool_name) {
        if let Some(cmd) = command {
            let analysis = crate::permission::analyze_shell_command(cmd, &[], &[]);
            if analysis.is_simple_single_command()
                && !analysis.is_destructive
                && let Some(prefix) = analysis.suggested_prefix
            {
                let mut pattern = ToolPermissionPattern::simple(tool_name)
                    .with_commands(vec![format!("{prefix} *")]);
                if !paths.is_empty() {
                    pattern =
                        pattern.with_paths(paths.iter().map(|s| (*s).to_string()).collect());
                }
                return pattern;
            }
        }
        return scoped_pattern(tool_name, command, paths, host);
    }

    if matches!(
        tool_name,
        "edit" | "write_file" | "write_to_file" | "read_file"
    ) && paths.len() == 1
    {
        let raw = paths[0];
        let p = std::path::Path::new(raw);
        if let Some(parent) = p.parent().and_then(|d| d.to_str())
            && !parent.is_empty()
            && parent != "/"
            && parent != "."
        {
            let dir_glob = format!("{}/*", parent.trim_end_matches(['/', '\\']));
            return ToolPermissionPattern::simple(tool_name).with_paths(vec![dir_glob]);
        }
    }

    scoped_pattern(tool_name, command, paths, host)
}

/// Extract a command-like fingerprint used for permission scoping.
/// Shell uses `command`; repl synthesizes `language:interpreter:action:code`;
/// skill scripts scope to `skill:<skill>:<script>`; MCP tools scope to a compact
/// argument fingerprint so approving one MCP call doesn't allow arbitrary args.
fn invocation_command(tool_name: &str, args: &Value) -> Option<String> {
    if let Some(cmd) = args.get("command").and_then(|v| v.as_str()) {
        return Some(cmd.to_string());
    }
    if tool_name == "repl" {
        return crate::tools::repl::repl_permission_fingerprint(args);
    }
    if tool_name == "skill_run_script" {
        let skill = args.get("skill").and_then(|v| v.as_str()).unwrap_or("");
        let script = args.get("script").and_then(|v| v.as_str()).unwrap_or("");
        return Some(format!("skill:{skill}:{script}"));
    }
    if tool_name.starts_with("mcp__") {
        let serialized = serde_json::to_string(args).unwrap_or_default();
        let capped = if serialized.len() > 256 {
            let cut = crate::util::floor_char_boundary(&serialized, 256);
            &serialized[..cut]
        } else {
            serialized.as_str()
        };
        return Some(format!("mcp_args:{capped}"));
    }
    None
}

/// Fast-path path extraction for built-in tools (zero recursive JSON walk on
/// common tools) plus `glob` pattern root extraction to close absolute/parent
/// glob sandbox bypasses. Falls back to recursive [`invocation_paths`] for
/// unknown/MCP tools.
fn extract_tool_paths(tool_name: &str, args: &Value) -> Vec<String> {
    match tool_name {
        "read_file" | "write_file" | "write_to_file" => {
            let mut out = Vec::with_capacity(1);
            for key in ["path", "file_path", "TargetFile"] {
                if let Some(s) = args.get(key).and_then(Value::as_str) {
                    out.push(s.to_string());
                }
            }
            out.sort();
            out.dedup();
            out
        }
        "edit" => {
            let mut out = Vec::with_capacity(1);
            for key in ["file_path", "path"] {
                if let Some(s) = args.get(key).and_then(Value::as_str) {
                    out.push(s.to_string());
                }
            }
            out.sort();
            out.dedup();
            out
        }
        "grep" => args
            .get("path")
            .and_then(Value::as_str)
            .map(|s| vec![s.to_string()])
            .unwrap_or_default(),
        "glob" => {
            let mut out = Vec::with_capacity(2);
            if let Some(s) = args.get("path").and_then(Value::as_str) {
                out.push(s.to_string());
            }
            if let Some(pat) = args.get("pattern").and_then(Value::as_str)
                && let Some(root) = extract_glob_pattern_root(pat)
            {
                out.push(root);
            }
            out.sort();
            out.dedup();
            out
        }
        "shell" | "repl" => {
            let mut out = Vec::with_capacity(1);
            for key in ["working_dir", "cwd"] {
                if let Some(s) = args.get(key).and_then(Value::as_str) {
                    out.push(s.to_string());
                }
            }
            out.sort();
            out.dedup();
            out
        }
        "webfetch"
        | "tavily_search"
        | "ask_user"
        | "todo_write"
        | "todo_read"
        | "todo_list"
        | "todo_update"
        | "todo_clear"
        | "subagent"
        | "subagents" => Vec::new(),
        _ => invocation_paths(args),
    }
}

/// Extract a concrete directory/path prefix from a `glob` pattern whenever the
/// pattern could escape the workspace (absolute path, `~`, `..`, or Windows drive).
fn extract_glob_pattern_root(pattern: &str) -> Option<String> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return None;
    }
    let has_drive = trimmed.len() >= 2
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':';
    let potentially_escaping = trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.starts_with('~')
        || trimmed.contains("..")
        || has_drive;
    if !potentially_escaping {
        return None;
    }
    let first_meta = trimmed.find(['*', '?', '[', '{']).unwrap_or(trimmed.len());
    let static_prefix = &trimmed[..first_meta];
    if static_prefix.is_empty() {
        return Some(trimmed.to_string());
    }
    let root = if static_prefix == "/" || static_prefix == "\\" {
        static_prefix
    } else if let Some(idx) = static_prefix.rfind(['/', '\\']) {
        if idx == 0 {
            &static_prefix[..1]
        } else {
            &static_prefix[..idx]
        }
    } else {
        static_prefix
    };
    Some(root.to_string())
}

/// Extract every filesystem target exposed by the built-in tool schemas. A
/// permission decision is only as strong as its argument extraction: checking
/// just the first source path lets copy/move-style tools smuggle a second path.
fn invocation_paths(args: &Value) -> Vec<String> {
    const PATH_KEYS: &[&str] = &[
        "path",
        "file_path",
        "file",
        "working_dir",
        "cwd",
        "source",
        "destination",
        "src",
        "dst",
    ];
    let mut paths = Vec::new();
    fn visit(value: &Value, path_keys: &[&str], paths: &mut Vec<String>) {
        match value {
            Value::Object(object) => {
                for (key, value) in object {
                    if path_keys.contains(&key.as_str()) {
                        match value {
                            Value::String(path) => paths.push(path.clone()),
                            Value::Array(values) => paths.extend(
                                values
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .map(ToOwned::to_owned),
                            ),
                            _ => {}
                        }
                    }
                    visit(value, path_keys, paths);
                }
            }
            Value::Array(values) => {
                for value in values {
                    visit(value, path_keys, paths);
                }
            }
            _ => {}
        }
    }
    visit(args, PATH_KEYS, &mut paths);
    paths.sort();
    paths.dedup();
    paths
}

fn normalize_host(value: &str) -> String {
    url::Url::parse(value)
        .ok()
        .and_then(|url| url.host_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| value.trim().to_ascii_lowercase())
}

fn scoped_approval_key(run_id: Option<&str>, prompt_id: &str) -> String {
    match run_id {
        Some(run_id) => format!("{run_id}:{prompt_id}"),
        None => prompt_id.to_string(),
    }
}

#[cfg(test)]
mod scope_tests {
    use super::*;

    #[test]
    fn extracts_all_nested_invocation_paths() {
        let args = serde_json::json!({
            "source": "a.txt",
            "operations": [{ "destination": "b.txt" }, { "paths": ["ignored"] }],
            "nested": { "file_path": ["c.txt", "d.txt"] }
        });
        assert_eq!(
            invocation_paths(&args),
            vec!["a.txt", "b.txt", "c.txt", "d.txt"]
        );
    }

    #[test]
    fn normalizes_urls_to_hosts() {
        assert_eq!(normalize_host("https://EXAMPLE.com/a?q=1"), "example.com");
        assert_eq!(normalize_host("LOCALHOST"), "localhost");
    }

    #[test]
    fn scopes_subagent_approval_waiters_to_the_parent_run() {
        assert_eq!(
            scoped_approval_key(Some("run-a"), "prompt-1"),
            "run-a:prompt-1"
        );
        assert_ne!(
            scoped_approval_key(Some("run-a"), "prompt-1"),
            scoped_approval_key(Some("run-b"), "prompt-1")
        );
    }
}

#[cfg(test)]
mod empty_success_tests {
    use super::*;
    use crate::hooks::HookRegistry;
    use crate::permission::{PermissionMode, PermissionPolicy};
    use crate::tools::Tool;
    use crate::types::{FunctionCall, ToolCall, ToolExecutionMode};
    use async_trait::async_trait;
    use serde_json::{Value, json};

    /// Tool that succeeds with an empty string — same shape as `mkdir` / `true`.
    struct SilentOkTool;
    struct SlowTool;

    #[async_trait]
    impl Tool for SilentOkTool {
        fn name(&self) -> &str {
            "silent_ok"
        }

        fn description(&self) -> &str {
            "returns empty success"
        }

        fn parameters_schema(&self) -> Value {
            json!({"type": "object", "properties": {}})
        }

        async fn execute(&self, _args: Value) -> anyhow::Result<String> {
            Ok(String::new())
        }
    }

    #[async_trait]
    impl Tool for SlowTool {
        fn name(&self) -> &str {
            "slow"
        }

        fn description(&self) -> &str {
            "waits until cancelled"
        }

        fn parameters_schema(&self) -> Value {
            json!({"type": "object", "properties": {}})
        }

        async fn execute(&self, _args: Value) -> anyhow::Result<String> {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            Ok("finished".to_string())
        }
    }

    #[tokio::test]
    async fn empty_successful_tool_result_is_not_marked_aborted() {
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(SilentOkTool));

        let mut policy = PermissionPolicy::with_builtin_defaults().with_mode(PermissionMode::Yolo);
        let mut orchestrator = ToolOrchestrator::new(
            &registry,
            &mut policy,
            Arc::new(Mutex::new(HookRegistry::new())),
            ToolExecutionMode::Parallel,
            CancellationToken::new(),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );

        let calls = vec![ToolCall {
            id: "call-1".into(),
            call_type: "function".into(),
            function: FunctionCall {
                name: "silent_ok".into(),
                arguments: "{}".into(),
            },
        }];

        let results = orchestrator.execute_tools(&calls, &|_, _| {}).await;
        assert_eq!(results.len(), 1);
        assert_eq!(
            results[0], "",
            "empty success must stay empty, not become Aborted"
        );
        assert!(
            !crate::runtime::execution::tool_result_is_error(&results[0]),
            "empty success must not be treated as an error"
        );
    }

    #[tokio::test]
    async fn cancelled_unfinished_tool_is_still_aborted() {
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(SilentOkTool));

        let cancel = CancellationToken::new();
        cancel.cancel();

        let mut policy = PermissionPolicy::with_builtin_defaults().with_mode(PermissionMode::Yolo);
        let mut orchestrator = ToolOrchestrator::new(
            &registry,
            &mut policy,
            Arc::new(Mutex::new(HookRegistry::new())),
            ToolExecutionMode::Parallel,
            cancel,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );

        let calls = vec![ToolCall {
            id: "call-1".into(),
            call_type: "function".into(),
            function: FunctionCall {
                name: "silent_ok".into(),
                arguments: "{}".into(),
            },
        }];

        let results = orchestrator.execute_tools(&calls, &|_, _| {}).await;
        assert_eq!(results, vec!["Aborted".to_string()]);
    }

    #[tokio::test]
    async fn in_flight_generic_cancel_is_not_mislabeled_as_a_steer() {
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(SlowTool));

        let cancel = CancellationToken::new();
        let cancel_soon = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            cancel_soon.cancel();
        });

        let mut policy = PermissionPolicy::with_builtin_defaults().with_mode(PermissionMode::Yolo);
        let mut orchestrator = ToolOrchestrator::new(
            &registry,
            &mut policy,
            Arc::new(Mutex::new(HookRegistry::new())),
            ToolExecutionMode::Parallel,
            cancel,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        let calls = vec![ToolCall {
            id: "call-slow".into(),
            call_type: "function".into(),
            function: FunctionCall {
                name: "slow".into(),
                arguments: "{}".into(),
            },
        }];

        let results = orchestrator.execute_tools(&calls, &|_, _| {}).await;

        assert_eq!(results, vec!["Aborted".to_string()]);
    }

    #[tokio::test]
    async fn plan_mode_blocks_non_artifact_write_file_and_allows_plan_md() {
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(crate::tools::write_file::WriteFileTool));

        let sid = format!("plan-guard-test-{}", uuid::Uuid::new_v4());
        let workspace = tempfile::tempdir().expect("tempdir");
        let mut policy = PermissionPolicy::with_builtin_defaults().with_mode(PermissionMode::Yolo);
        let mut orchestrator = ToolOrchestrator::new(
            &registry,
            &mut policy,
            Arc::new(Mutex::new(HookRegistry::new())),
            ToolExecutionMode::Sequential,
            CancellationToken::new(),
            None,
            None,
            None,
            Some(sid.clone()),
            Some("p1".into()),
            None,
            Some(workspace.path().to_string_lossy().to_string()),
        )
        .with_agent_mode(crate::mode::AgentMode::Plan);

        let calls = vec![
            ToolCall {
                id: "call-blocked".into(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "write_file".into(),
                    arguments: serde_json::json!({
                        "path": "src/main.rs",
                        "content": "fn main() {}"
                    })
                    .to_string(),
                },
            },
            ToolCall {
                id: "call-allowed".into(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "write_file".into(),
                    arguments: serde_json::json!({
                        "path": "plan.md",
                        "content": "# Plan\n"
                    })
                    .to_string(),
                },
            },
        ];

        let results = orchestrator.execute_tools(&calls, &|_, _| {}).await;
        assert!(
            results[0].contains("Permission denied") && results[0].contains("Plan mode"),
            "expected Plan mode denial, got: {}",
            results[0]
        );
        assert!(
            !workspace.path().join("src/main.rs").exists(),
            "blocked source file must not be written"
        );
        assert!(
            results[1].contains("Successfully wrote"),
            "expected plan.md write to succeed, got: {}",
            results[1]
        );
        let expected_artifact = crate::paths::session_artifacts_dir(&sid).join("plan.md");
        assert!(expected_artifact.is_file());
        let _ = std::fs::remove_dir_all(crate::paths::session_dir(&sid));
    }
}
