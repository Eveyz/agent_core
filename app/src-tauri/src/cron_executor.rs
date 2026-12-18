//! Desktop executor for scheduled tasks (`CronEngine`).
//!
//! Implements the **1 Cron Job = 1 Persistent Dedicated Chat Thread** model:
//! - Every scheduled task owns a deterministic chat session (`cron-<job_id>`,
//!   `session_type = "cron"`) nested under its associated Project (or Ad-hoc Chat
//!   when no project is selected).
//! - Each run executes with a **fresh** LLM context (no token bloat across
//!   dozens of recurring runs), and appends its timestamped prompt + full
//!   assistant/tool transcript onto the job's persistent chat thread while
//!   anchoring the chat's `model_window` to the latest run so the user can
//!   immediately ask follow-up questions in that chat.
//! - Supports **Prompt**, **Workflow**, and **Agent** targets, all publishing
//!   results (and failure notices) into the task's dedicated chat and emitting
//!   `"cronjob-chat-updated"` for real-time chat reload and unread indicators.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agent_core::agent_registry::{
    CustomAgentContextMode, CustomAgentInvocation, CustomAgentRunner,
};
use agent_core::cron::{
    cron_session_id, CronExecutionOutcome, CronJob, CronPermissionProfile, CronTargetType,
    CronTaskExecutor,
};
use agent_core::permission::{ApprovalChoice, OsSandboxMode, PermissionConfig, PermissionMode};
use agent_core::runtime::input::ClarificationAnswers;
use agent_core::workflow::runtime::{
    DurableWorkflowRuntime, ObserveRun, RunScope, RunStatus, SqliteWorkflowStore, StartRun,
    WorkflowAuthoringService, WorkflowCommand, WorkflowRuntime, WorkflowSource,
};
use agent_core::{
    AgentMode, Brain, CancellationToken, CreateRunRequest, Message, ProjectManager, Role,
    RunCommand, RunEvent, RunManager, SessionManager, UserIntent, WorkspaceLeaseManager,
};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use chrono::Local;
use parking_lot::{Mutex, RwLock};
use tauri::{AppHandle, Emitter};

/// Canonical chat title for a scheduled task's dedicated chat thread.
pub(crate) fn cron_chat_title(job_name: &str) -> String {
    format!("[Scheduled] {}", job_name.trim())
}

/// Resolve the associated Project ID and working directory for a cron job's
/// dedicated chat session (`cron-<job_id>`).
pub(crate) fn resolve_project_and_cwd_for_cron(
    project_manager: &Mutex<ProjectManager>,
    project_opt: Option<&str>,
    chat_session_id: &str,
) -> Result<(String, String)> {
    if let Some(raw) = project_opt.map(str::trim).filter(|s| !s.is_empty()) {
        if raw != "__adhoc_chat__" {
            let pm = project_manager.lock();
            if let Ok(Some(proj)) = pm.get(raw) {
                return Ok((proj.id, proj.path));
            }
            if let Ok(all) = pm.list() {
                if let Some(proj) = all.into_iter().find(|p| p.path == raw) {
                    return Ok((proj.id, proj.path));
                }
            }
        }
    }

    let session_dir = agent_core::paths::session_dir(chat_session_id);
    std::fs::create_dir_all(&session_dir).with_context(|| {
        format!(
            "failed to create scheduled session dir {}",
            session_dir.display()
        )
    })?;
    Ok((
        "__adhoc_chat__".to_string(),
        session_dir.to_string_lossy().to_string(),
    ))
}

fn format_trigger_prefix(trigger_kind: &str) -> String {
    let stamp = Local::now().format("%Y-%m-%d %H:%M");
    match trigger_kind.trim().to_ascii_lowercase().as_str() {
        "manual" => format!("▶ [Manual Run · {stamp}]"),
        "catchup" => format!("↻ [Catch-up Run · {stamp}]"),
        _ => format!("🕒 [Scheduled Run · {stamp}]"),
    }
}

fn clip_toast_preview(text: &str) -> String {
    let clean = text.trim();
    if clean.chars().count() <= 160 {
        return clean.to_string();
    }
    let prefix: String = clean.chars().take(160).collect();
    format!("{prefix}…")
}

/// Production desktop executor wired into `agent_core::CronEngine`.
pub(crate) struct DesktopCronExecutor {
    pub(crate) app_handle: AppHandle,
    pub(crate) brain_snapshot: Arc<RwLock<Arc<Brain>>>,
    pub(crate) project_manager: Arc<Mutex<ProjectManager>>,
    pub(crate) session_manager: Arc<SessionManager>,
    pub(crate) storage: agent_core::memory::storage::Storage,
    pub(crate) workflow_runtime: Arc<DurableWorkflowRuntime<SqliteWorkflowStore>>,
    pub(crate) workflow_authoring: Arc<WorkflowAuthoringService>,
    pub(crate) workspace_leases: WorkspaceLeaseManager,
}

impl DesktopCronExecutor {
    /// Map a scheduled task's unattended security profile to `(AgentMode, PermissionConfig)`.
    ///
    /// Preserves the user's configured `blacklist`, `protected_paths`, `sandbox_paths`,
    /// and `scrub_sensitive_env` while enforcing an unattended execution mode and OS sandbox.
    pub(crate) fn resolve_permission_profile(
        base: &PermissionConfig,
        raw_profile: &str,
    ) -> (AgentMode, PermissionConfig) {
        let mut perm = base.clone();
        match CronPermissionProfile::parse(raw_profile) {
            CronPermissionProfile::ReadOnlySafe => {
                perm.mode = PermissionMode::Standard;
                perm.sandbox_mode = OsSandboxMode::ReadOnly;
                (AgentMode::Ask, perm)
            }
            CronPermissionProfile::WorkspaceAuto => {
                perm.mode = PermissionMode::Permissive;
                perm.sandbox_mode = OsSandboxMode::WorkspaceWrite;
                (AgentMode::Build, perm)
            }
            CronPermissionProfile::Strict => {
                perm.mode = PermissionMode::Developer;
                perm.sandbox_mode = OsSandboxMode::WorkspaceWrite;
                (AgentMode::Build, perm)
            }
        }
    }

    /// Append a completed/failed run's messages onto the job's single dedicated
    /// chat session and emit `"cronjob-chat-updated"` to refresh the UI live.
    #[allow(clippy::too_many_arguments)]
    async fn append_to_job_chat(
        &self,
        job: &CronJob,
        chat_session_id: &str,
        project_id: &str,
        cwd: &str,
        model_name: &str,
        turn_messages: Vec<Message>,
        status: &str,
        preview: &str,
    ) -> Result<()> {
        let sm = self.session_manager.clone();
        let sid = chat_session_id.to_string();
        let pid = project_id.to_string();
        let cwd_owned = cwd.to_string();
        let model = model_name.to_string();
        let title = cron_chat_title(&job.name);
        tokio::task::spawn_blocking(move || {
            sm.append_cron_turn(&sid, &pid, &cwd_owned, &model, &title, &turn_messages)
        })
        .await
        .context("scheduled chat append task failed")??;

        let _ = self.app_handle.emit(
            "cronjob-chat-updated",
            serde_json::json!({
                "job_id": job.id,
                "job_name": job.name,
                "session_id": chat_session_id,
                "project_id": project_id,
                "status": status,
                "preview": clip_toast_preview(preview),
            }),
        );
        Ok(())
    }

    async fn execute_prompt(
        &self,
        job: &CronJob,
        run_id: &str,
        trigger_kind: &str,
        cancel_token: CancellationToken,
    ) -> Result<CronExecutionOutcome> {
        let prompt_body = job.prompt.trim();
        if prompt_body.is_empty() {
            return Err(anyhow!(
                "Scheduled prompt task '{}' has an empty prompt",
                job.name
            ));
        }

        let base_brain = self.brain_snapshot.read().clone();
        let (agent_mode, perm_cfg) =
            Self::resolve_permission_profile(base_brain.permissions(), &job.permission_level);
        let scoped_brain = base_brain.clone_with_permission_override(
            job.model.as_deref(),
            agent_mode,
            perm_cfg,
        )?;

        let chat_session_id = cron_session_id(&job.id);
        let (project_id, cwd) = resolve_project_and_cwd_for_cron(
            &self.project_manager,
            job.project.as_deref(),
            &chat_session_id,
        )?;
        let model_name = scoped_brain.current_model_name().to_string();

        // Use an ephemeral execution session ID for skill activation so RunManager
        // runs with fresh context and NEVER overwrites `cron-<job_id>`'s prior runs.
        let exec_session_id = format!("cron-exec-{run_id}");
        let mut active_skills = Vec::new();
        if !job.skills.is_empty() {
            if let Ok(Some(skill_mgr)) =
                scoped_brain.skill_manager_for_workspace(Some(Path::new(&cwd)))
            {
                let mut mgr = skill_mgr.lock();
                for skill in &job.skills {
                    let trimmed = skill.trim();
                    if !trimmed.is_empty() && mgr.activate_for(Some(&exec_session_id), trimmed) {
                        active_skills.push(trimmed.to_string());
                    }
                }
            }
        }

        let trigger_prefix = format_trigger_prefix(trigger_kind);
        let display_user_text = if active_skills.is_empty() {
            format!("{trigger_prefix}\n\n{prompt_body}")
        } else {
            format!(
                "{trigger_prefix} · Skills: {}\n\n{prompt_body}",
                active_skills.join(", ")
            )
        };
        let prompt_text = if active_skills.is_empty() {
            prompt_body.to_string()
        } else {
            format!(
                "[Scheduled Task: {} | Active Skills: {}]\n\n{}",
                job.name,
                active_skills.join(", "),
                prompt_body
            )
        };

        // Intentionally omit `with_session_manager` on the ephemeral RunManager:
        // we append the completed turn atomically into `cron-<job_id>` below.
        let run_manager = RunManager::new(scoped_brain.clone())
            .with_workspace_leases(self.workspace_leases.clone());

        let created = run_manager
            .create_run_from(CreateRunRequest {
                intent: UserIntent::Prompt { text: prompt_text },
                session_id: Some(exec_session_id.clone()),
                working_dir: Some(cwd.clone()),
                history: Vec::new(),
                preloaded_history: None,
                initial_goal: None,
                initial_goal_completed: false,
                user_images: Vec::new(),
                existing_prompt_id: None,
                scoped_tool_factory: None,
            })
            .await?;

        let mut rx = run_manager.subscribe(&created.run_id).await?;
        run_manager
            .command(&created.run_id, RunCommand::Start)
            .await?;

        let run_result: Result<String> = loop {
            tokio::select! {
                biased;
                _ = cancel_token.cancelled() => {
                    run_manager.shutdown_all().await;
                    break Err(anyhow!("Scheduled task cancelled or timed out"));
                }
                recv = rx.recv() => {
                    match recv {
                        Ok(env) => match env.event {
                            RunEvent::ApprovalRequired { prompt_id, tool_name, .. } => {
                                // Unattended scheduled runs MUST NOT deadlock waiting for a human popup.
                                let _ = run_manager
                                    .resolve_approval(
                                        Some(&created.run_id),
                                        &prompt_id,
                                        ApprovalChoice::DenyWithFeedback(format!(
                                            "Unattended scheduled task '{}' cannot request interactive approval for tool '{}'. Continue using permitted read/workspace actions or summarize what could not be executed.",
                                            job.name, tool_name
                                        )),
                                    )
                                    .await;
                            }
                            RunEvent::InputRequested { prompt_id, .. } => {
                                // Prevent ask_user from hanging an unattended background run.
                                let _ = run_manager
                                    .resolve_input(
                                        Some(&created.run_id),
                                        &prompt_id,
                                        ClarificationAnswers::default(),
                                    )
                                    .await;
                            }
                            RunEvent::RunCompleted { final_text } => {
                                break Ok(final_text);
                            }
                            RunEvent::RunFailed { error } => {
                                break Err(anyhow!("{error}"));
                            }
                            RunEvent::RunCancelled { reason } => {
                                break Err(anyhow!("Scheduled run cancelled: {reason}"));
                            }
                            _ => {}
                        },
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            break Err(anyhow!("Scheduled prompt run event stream closed unexpectedly"));
                        }
                    }
                }
            }
        };

        let snapshot_msgs = run_manager
            .context_snapshot_for_run(&created.run_id)
            .await
            .unwrap_or_default();
        scoped_brain.clear_skill_session(&exec_session_id);

        match run_result {
            Ok(final_text) => {
                let mut turn_messages: Vec<Message> = snapshot_msgs
                    .into_iter()
                    .filter(|m| m.role != Role::System)
                    .collect();

                if let Some(first_user) = turn_messages.iter_mut().find(|m| m.role == Role::User) {
                    first_user.content = Some(display_user_text);
                } else {
                    turn_messages.insert(0, Message::user(&display_user_text));
                }
                if !turn_messages.iter().any(|m| m.role == Role::Assistant) {
                    let mut assistant = Message::assistant(&final_text);
                    assistant.model = Some(model_name.clone());
                    turn_messages.push(assistant);
                } else {
                    for msg in &mut turn_messages {
                        if msg.role == Role::Assistant && msg.model.is_none() {
                            msg.model = Some(model_name.clone());
                        }
                    }
                }

                let _ = self
                    .append_to_job_chat(
                        job,
                        &chat_session_id,
                        &project_id,
                        &cwd,
                        &model_name,
                        turn_messages,
                        "completed",
                        &final_text,
                    )
                    .await;

                Ok(CronExecutionOutcome {
                    session_id: Some(chat_session_id),
                    output_preview: Some(final_text),
                })
            }
            Err(err) => {
                let err_str = err.to_string();
                let status = if err_str.to_ascii_lowercase().contains("cancel") {
                    "cancelled"
                } else {
                    "failed"
                };
                let mut assistant = Message::assistant(&format!("❌ {err_str}"));
                assistant.model = Some(model_name.clone());
                let _ = self
                    .append_to_job_chat(
                        job,
                        &chat_session_id,
                        &project_id,
                        &cwd,
                        &model_name,
                        vec![Message::user(&display_user_text), assistant],
                        status,
                        &err_str,
                    )
                    .await;
                Err(err)
            }
        }
    }

    async fn execute_workflow(
        &self,
        job: &CronJob,
        run_id: &str,
        trigger_kind: &str,
        cancel_token: CancellationToken,
    ) -> Result<CronExecutionOutcome> {
        let workflow_id = job
            .target_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow!(
                    "Scheduled workflow task '{}' is missing a target workflow ID",
                    job.name
                )
            })?
            .to_string();

        let base_brain = self.brain_snapshot.read().clone();
        let (_agent_mode, perm_cfg) =
            Self::resolve_permission_profile(base_brain.permissions(), &job.permission_level);
        let model_name = job
            .model
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| base_brain.current_model_name())
            .to_string();

        let authoring = self.workflow_authoring.clone();
        let wid = workflow_id.clone();
        let perm_for_compile = perm_cfg.clone();
        let (workflow_name, spec) = tokio::task::spawn_blocking(move || -> Result<_> {
            let entry = authoring.get_library_entry(&wid)?;
            let name = entry.name.clone();
            let draft = entry
                .workflow
                .ok_or_else(|| anyhow!("Workflow '{wid}' has no runnable draft"))?;
            let compiled = authoring.compile(&draft, &perm_for_compile)?;
            Ok((name, compiled))
        })
        .await
        .context("workflow compile task failed")??;

        let chat_session_id = cron_session_id(&job.id);
        let (project_id, cwd) = resolve_project_and_cwd_for_cron(
            &self.project_manager,
            job.project.as_deref(),
            &chat_session_id,
        )?;

        let trimmed_input = job.prompt.trim();
        let input = if trimmed_input.is_empty() {
            serde_json::json!({})
        } else if let Ok(val @ serde_json::Value::Object(_)) =
            serde_json::from_str::<serde_json::Value>(trimmed_input)
        {
            val
        } else {
            serde_json::json!({
                "prompt": trimmed_input,
                "input": trimmed_input,
            })
        };

        let trigger_prefix = format_trigger_prefix(trigger_kind);
        let display_user_text = if trimmed_input.is_empty() || trimmed_input == "{}" {
            format!("{trigger_prefix} · Workflow: {workflow_name}")
        } else {
            format!("{trigger_prefix} · Workflow: {workflow_name}\n\n{trimmed_input}")
        };

        let receipt = self
            .workflow_runtime
            .start(StartRun {
                request_id: format!("cron:{}:{run_id}", job.id),
                source: WorkflowSource::Inline(spec),
                input,
                scope: RunScope {
                    session_id: format!("cron-wf-{run_id}"),
                    continuation_key: workflow_id,
                    project_id: project_id.clone(),
                    workspace: cwd.clone(),
                    permission_ceiling: Some(perm_cfg),
                    trigger: "cronjob".to_string(),
                    ..Default::default()
                },
            })
            .await?;

        let mut last_sequence = None;
        let wf_result: Result<String> = loop {
            let obs = self
                .workflow_runtime
                .observe(ObserveRun {
                    run_id: receipt.run_id.clone(),
                    after_sequence: last_sequence,
                })
                .await?;
            last_sequence = Some(obs.snapshot.last_sequence);

            if obs.snapshot.status.is_terminal() {
                break match obs.snapshot.status {
                    RunStatus::Succeeded => {
                        let preview = match &obs.snapshot.output {
                            serde_json::Value::Null => {
                                "Workflow completed successfully.".to_string()
                            }
                            serde_json::Value::String(s) => s.clone(),
                            other => serde_json::to_string_pretty(other)
                                .unwrap_or_else(|_| "Workflow completed.".to_string()),
                        };
                        Ok(preview)
                    }
                    RunStatus::Failed | RunStatus::NeedsAttention => {
                        let msg = if obs.snapshot.error.trim().is_empty() {
                            format!("Workflow finished with status {:?}", obs.snapshot.status)
                        } else {
                            obs.snapshot.error
                        };
                        Err(anyhow!("{msg}"))
                    }
                    RunStatus::Cancelled => Err(anyhow!("Workflow run was cancelled")),
                    _ => Err(anyhow!("Unexpected terminal workflow status")),
                };
            }

            tokio::select! {
                biased;
                _ = cancel_token.cancelled() => {
                    let _ = self
                        .workflow_runtime
                        .command(
                            &receipt.run_id,
                            WorkflowCommand::Cancel {
                                command_id: format!("cron-cancel:{}", uuid::Uuid::new_v4()),
                                reason: "Scheduled task cancelled or timed out".to_string(),
                            },
                        )
                        .await;
                    break Err(anyhow!("Scheduled workflow cancelled or timed out"));
                }
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
        };

        match wf_result {
            Ok(preview) => {
                let mut assistant = Message::assistant(&preview);
                assistant.model = Some(model_name.clone());
                let _ = self
                    .append_to_job_chat(
                        job,
                        &chat_session_id,
                        &project_id,
                        &cwd,
                        &model_name,
                        vec![Message::user(&display_user_text), assistant],
                        "completed",
                        &preview,
                    )
                    .await;
                Ok(CronExecutionOutcome {
                    session_id: Some(chat_session_id),
                    output_preview: Some(preview),
                })
            }
            Err(err) => {
                let err_str = err.to_string();
                let mut assistant = Message::assistant(&format!("❌ {err_str}"));
                assistant.model = Some(model_name.clone());
                let _ = self
                    .append_to_job_chat(
                        job,
                        &chat_session_id,
                        &project_id,
                        &cwd,
                        &model_name,
                        vec![Message::user(&display_user_text), assistant],
                        "failed",
                        &err_str,
                    )
                    .await;
                Err(err)
            }
        }
    }

    async fn execute_agent(
        &self,
        job: &CronJob,
        run_id: &str,
        trigger_kind: &str,
        cancel_token: CancellationToken,
    ) -> Result<CronExecutionOutcome> {
        let agent_id = job
            .target_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow!(
                    "Scheduled agent task '{}' is missing a target agent ID",
                    job.name
                )
            })?
            .to_string();

        let storage = self.storage.clone();
        let def = {
            let aid = agent_id.clone();
            tokio::task::spawn_blocking(move || agent_core::agent_registry::get(&storage, &aid))
                .await
                .context("agent lookup task failed")??
        };

        let base_brain = self.brain_snapshot.read().clone();
        let (agent_mode, profile_perm) =
            Self::resolve_permission_profile(base_brain.permissions(), &job.permission_level);

        let mut agent_perm =
            agent_core::agent_registry::build_permission_config(&def, &profile_perm);
        // Never allow an agent definition to exceed the scheduled job's OS sandbox ceiling.
        agent_perm.sandbox_mode = match (agent_perm.sandbox_mode, profile_perm.sandbox_mode) {
            (OsSandboxMode::ReadOnly, _) | (_, OsSandboxMode::ReadOnly) => OsSandboxMode::ReadOnly,
            (OsSandboxMode::WorkspaceWrite, _) | (_, OsSandboxMode::WorkspaceWrite) => {
                OsSandboxMode::WorkspaceWrite
            }
            (OsSandboxMode::Off, OsSandboxMode::Off) => OsSandboxMode::Off,
        };
        if CronPermissionProfile::parse(&job.permission_level)
            == CronPermissionProfile::ReadOnlySafe
        {
            agent_perm.mode = PermissionMode::Standard;
        }

        let scoped_brain = base_brain.clone_with_permission_override(
            job.model.as_deref(),
            agent_mode,
            agent_perm.clone(),
        )?;

        let chat_session_id = cron_session_id(&job.id);
        let (project_id, cwd) = resolve_project_and_cwd_for_cron(
            &self.project_manager,
            job.project.as_deref(),
            &chat_session_id,
        )?;
        let model_name = scoped_brain.current_model_name().to_string();
        let agent_name = def.name.clone();

        let input = if job.prompt.trim().is_empty() {
            format!("Execute scheduled task '{}'.", job.name)
        } else {
            job.prompt.clone()
        };
        let trigger_prefix = format_trigger_prefix(trigger_kind);
        let display_user_text = format!("{trigger_prefix} · Agent: {agent_name}\n\n{input}");

        let runner = CustomAgentRunner::new(
            self.storage.clone(),
            Arc::new(scoped_brain),
            self.session_manager.clone(),
        );

        let agent_result = runner
            .run(CustomAgentInvocation {
                agent: def,
                input,
                session_id: format!("cron-agent-{run_id}"),
                working_dir: Some(cwd.clone()),
                workflow_run_id: None,
                trigger: "cronjob".to_string(),
                permission_config: agent_perm,
                approval_resolver: None,
                cancel_token,
                event_tx: None,
                subagent_depth: 0,
                context_mode: CustomAgentContextMode::Fresh,
                input_metadata: None,
                record_history: true,
                orchestration_context: None,
                swarm_context: None,
                channel_tool_context: None,
                projected_messages: None,
                projected_system_context: None,
                projected_trailing_context: None,
            })
            .await;

        match agent_result {
            Ok(result) => {
                let mut assistant = Message::assistant(&result.output);
                assistant.model = Some(model_name.clone());
                let _ = self
                    .append_to_job_chat(
                        job,
                        &chat_session_id,
                        &project_id,
                        &cwd,
                        &model_name,
                        vec![Message::user(&display_user_text), assistant],
                        "completed",
                        &result.output,
                    )
                    .await;
                Ok(CronExecutionOutcome {
                    session_id: Some(chat_session_id),
                    output_preview: Some(result.output),
                })
            }
            Err(err) => {
                let err_str = err.to_string();
                let mut assistant = Message::assistant(&format!("❌ {err_str}"));
                assistant.model = Some(model_name.clone());
                let _ = self
                    .append_to_job_chat(
                        job,
                        &chat_session_id,
                        &project_id,
                        &cwd,
                        &model_name,
                        vec![Message::user(&display_user_text), assistant],
                        "failed",
                        &err_str,
                    )
                    .await;
                Err(err)
            }
        }
    }
}

#[async_trait]
impl CronTaskExecutor for DesktopCronExecutor {
    async fn execute(
        &self,
        job: CronJob,
        run_id: String,
        trigger_kind: String,
        cancel_token: CancellationToken,
    ) -> Result<CronExecutionOutcome> {
        match CronTargetType::parse(&job.target_type) {
            CronTargetType::Prompt => {
                self.execute_prompt(&job, &run_id, &trigger_kind, cancel_token)
                    .await
            }
            CronTargetType::Workflow => {
                self.execute_workflow(&job, &run_id, &trigger_kind, cancel_token)
                    .await
            }
            CronTargetType::Agent => {
                self.execute_agent(&job, &run_id, &trigger_kind, cancel_token)
                    .await
            }
        }
    }
}
