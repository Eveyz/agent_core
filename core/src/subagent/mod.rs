use anyhow::{Context as _, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use crate::agent_registry::memory::AgentMemoryStore;

use crate::client::{ClientCacheHint, OpenAIClient};
use crate::config::ModelConfig;
use crate::context::Context;
use crate::runtime::agent_loop::{
    LoopPolicy, ModelCall, StreamCallbacks, StreamPartial, apply_compact_with_output_budget,
    promote_thinking_to_text,
};
use crate::runtime::event::RunEvent;
use crate::runtime::supervisor::ProcessSupervisor;
use crate::runtime::{EventGuard, LoopAction, LoopGuard};
use crate::tools::ToolRegistry;
use crate::types::{AgentEvent, EventSender, Message, MessageDelta};
use transcript::{TranscriptOutcome, TranscriptRecorder};

pub mod handoff;
pub mod spec;
pub mod transcript;

/// How the subagent's result should be formatted before returning to the parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultStrategy {
    /// Preserve current behaviour: all_text + tool_summary (backward-compat).
    Auto,
    /// Return complete last-turn text without truncation. Best for code / data.
    Full,
    /// Inject summarisation instruction; return only the last-turn text.
    Summary,
}

impl Default for ResultStrategy {
    fn default() -> Self {
        Self::Auto
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentConfig {
    pub system_prompt: String,
    pub tools: Vec<String>,
    pub max_iterations: usize,
    pub max_context_tokens: usize,

    // ── PLAN-0009 extensions (all optional, backward compatible) ──
    /// "provider/model" override; None = use the model_config passed to new().
    #[serde(default)]
    pub model: Option<String>,
    /// Skill names to inject into this subagent.
    #[serde(default)]
    pub skills: Vec<String>,
    /// Permission mode override (paranoid/standard/developer/permissive/yolo).
    #[serde(default)]
    pub permission_mode: Option<String>,
    /// None = per-agent memory disabled; Some(0/1/2) = stateless/standard/deep.
    #[serde(default)]
    pub memory_enabled: Option<u8>,
    /// Per-agent temperature override.
    #[serde(default)]
    pub temperature: Option<f64>,
    /// Result formatting strategy for the parent agent.
    #[serde(default)]
    pub result_strategy: ResultStrategy,
    /// Working directory for this subagent. When set, tools use this instead
    /// of the process CWD for relative path resolution. This avoids the race
    /// condition when multiple subagents run concurrently on the same thread pool.
    #[serde(default)]
    pub working_dir: Option<std::path::PathBuf>,
    /// Recovery transcript directory. When set, abort dumps land here instead
    /// of the global `~/.agverse/subagents` folder.
    #[serde(default)]
    pub transcript_root: Option<std::path::PathBuf>,
    /// Recursion depth from the top-level agent (0 = top-level Run's agent
    /// itself, 1 = its direct subagent, 2 = grand-subagent, …).
    /// Used by `spawn_single` to refuse spawning past the configured limit
    /// and to safely filter out meta-dispatch tools (`subagent`/`subagents`/
    /// `skill_list`/`skill_load`/`skill_deactivate`/`skill_reload`) so a
    /// subagent cannot recursively spawn new subagents beyond the limit.
    #[serde(default)]
    pub recursion_depth: u8,
}

/// Hard cap on subagent recursion depth.
pub const MAX_SUBAGENT_DEPTH: u8 = 3;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PersonaKey(String);

impl PersonaKey {
    pub fn parse(value: &str) -> Result<Self> {
        let valid = !value.is_empty()
            && value.len() <= 64
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
        if !valid {
            anyhow::bail!("invalid persona key: expected 1-64 ASCII letters, digits, '-' or '_'");
        }
        Ok(Self(value.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for SubagentConfig {
    fn default() -> Self {
        Self {
            system_prompt: "You are a focused sub-agent. Complete the given task and return the result. Be concise.".to_string(),
            tools: Vec::new(),
            max_iterations: 50,
            // Default matches ModelConfig default (128K).  When created
            // through spawn_single() it is overridden to the parent model's
            // actual value so modern 1M+ models get the full window.
            max_context_tokens: 128000,
            model: None,
            skills: Vec::new(),
            permission_mode: None,
            memory_enabled: None,
            temperature: None,
            result_strategy: ResultStrategy::Auto,
            working_dir: None,
            transcript_root: None,
            recursion_depth: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SubagentResult {
    pub subagent_id: String,
    pub role_name: String,
    /// Full accumulated text from all iterations.
    pub output: String,
    /// Text from only the final assistant turn (no intermediate reasoning).
    pub last_text: String,
    pub iterations_used: usize,
    pub success: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentMemoryIdentity {
    agent_id: String,
    memory_key: String,
}

impl AgentMemoryIdentity {
    pub fn new(agent_id: impl Into<String>, memory_key: impl Into<String>) -> Self {
        Self {
            agent_id: agent_id.into(),
            memory_key: memory_key.into(),
        }
    }

    pub fn agent_id(&self) -> &str {
        &self.agent_id
    }
    pub fn memory_key(&self) -> &str {
        &self.memory_key
    }
}

fn emit_nested(
    sink: &Option<Arc<dyn Fn(RunEvent) + Send + Sync>>,
    sender: Option<&EventSender>,
    event: AgentEvent,
) {
    if let Some(sink) = sink {
        if let Some(run_ev) = RunEvent::from_agent_event("", event) {
            sink(run_ev);
        }
        return;
    }
    if let Some(tx) = sender {
        let _ = tx.send(event);
    }
}

pub struct Subagent {
    pub id: String,
    pub role_name: String,
    config: SubagentConfig,
    client: OpenAIClient,
    context: Context,
    registry: ToolRegistry,
    permission_policy: crate::permission::PermissionPolicy,
    hook_registry: Arc<parking_lot::Mutex<crate::hooks::HookRegistry>>,
    /// Per-agent memory store (PLAN-0009). When set, memories are injected
    /// before execution and persisted after.
    memory_store: Option<Arc<AgentMemoryStore>>,
    /// The agent definition id this subagent was built from (for memory keying).
    memory_identity: Option<AgentMemoryIdentity>,
    pub session_id: Option<String>,
    /// Prompt id for artifact redirects (inherited from parent Run when present).
    pub prompt_id: Option<String>,
    pub parent_run_id: Option<String>,
    /// Optional cancel token — propagated from the parent Run so canceling the
    /// parent also stops the subagent. When `None`, a new token is created.
    pub cancel_token: Option<CancellationToken>,
    /// Optional process supervisor — when set, the subagent's ShellTool is
    /// replaced with a supervised version for process-group isolation.
    pub supervisor: Option<Arc<Mutex<ProcessSupervisor>>>,
    transcript: Option<Mutex<TranscriptRecorder>>,
    approval_resolver: Option<crate::runtime::ApprovalResolver>,
    /// When set, Nested emits `RunEvent::Subagent*` once to the parent Run
    /// instead of wrapping tool dialect as `AgentEvent` for later translation.
    run_event_sink: Option<Arc<dyn Fn(crate::runtime::event::RunEvent) + Send + Sync>>,
}

impl Subagent {
    pub fn new(
        role_name: &str,
        mut config: SubagentConfig,
        model_config: &ModelConfig,
        registry: ToolRegistry,
        permission_config: crate::permission::PermissionConfig,
    ) -> Self {
        if !config
            .system_prompt
            .starts_with(spec::SUBAGENT_PROMPT_SCHEMA)
            && !config
                .system_prompt
                .starts_with(&format!("[{}]", spec::SUBAGENT_PROMPT_SCHEMA))
        {
            config.system_prompt = spec::PromptLayers {
                base: config.system_prompt.clone(),
                output_contract: spec::output_contract(config.result_strategy).to_string(),
                ..Default::default()
            }
            .render();
        }
        let client = OpenAIClient::new(model_config.clone());
        let context = Context::new(&config.system_prompt, config.max_context_tokens);

        // Inherit the parent's permission posture (mode, sandbox paths,
        // blacklist, config rules, auto-allow level, persistent whitelist) so a
        // sandboxed/strict parent cannot spawn a less-strict subagent. The
        // subagent gets a fresh runtime whitelist for its own approvals.
        let permission_policy = crate::permission::PermissionPolicy::with_builtin_defaults()
            .with_config(&permission_config);

        let registry = Self::wire_working_dir(registry, &config);

        let id = uuid::Uuid::new_v4().to_string();
        let transcript = match config.transcript_root.as_ref() {
            Some(root) => TranscriptRecorder::new_in(root, &id).ok().map(Mutex::new),
            None => TranscriptRecorder::in_default_root(&id).map(Mutex::new),
        };
        Self {
            id,
            role_name: role_name.to_string(),
            config,
            client,
            context,
            registry,
            permission_policy,
            hook_registry: Arc::new(parking_lot::Mutex::new(crate::hooks::HookRegistry::new())),
            memory_store: None,
            memory_identity: None,
            session_id: None,
            prompt_id: None,
            parent_run_id: None,
            cancel_token: None,
            supervisor: None,
            transcript,
            approval_resolver: None,
            run_event_sink: None,
        }
    }

    /// Builder: attach a `ProcessSupervisor` (propagated from the parent Run)
    /// so the subagent's shell commands are managed within the same process group.
    pub fn with_supervisor(mut self, sv: Arc<Mutex<ProcessSupervisor>>) -> Self {
        self.wire_supervisor_to_registry(&sv);
        self.supervisor = Some(sv);
        self
    }

    /// Builder: attach a `CancellationToken` from the parent Run.
    pub fn with_cancel_token(mut self, ct: CancellationToken) -> Self {
        self.cancel_token = Some(ct);
        self
    }

    pub fn with_approval_resolver(mut self, resolver: crate::runtime::ApprovalResolver) -> Self {
        self.approval_resolver = Some(resolver);
        self
    }

    pub fn with_run_event_sink(
        mut self,
        sink: Arc<dyn Fn(crate::runtime::event::RunEvent) + Send + Sync>,
    ) -> Self {
        self.run_event_sink = Some(sink);
        self
    }

    pub fn with_runtime_scope(
        mut self,
        session_id: Option<String>,
        prompt_id: Option<String>,
        parent_run_id: Option<String>,
    ) -> Self {
        self.session_id = session_id.clone();
        self.prompt_id = prompt_id;
        self.parent_run_id = parent_run_id.clone();
        if let Some(recorder) = &self.transcript {
            recorder.lock().set_scope(session_id, parent_run_id);
        }
        self
    }

    /// Seed a saved conversational transcript before the next turn.
    ///
    /// System messages are intentionally ignored: the selected agent
    /// definition remains the sole owner of the system prompt, while the
    /// persisted transcript contributes only user/assistant/tool turns.
    pub fn with_history(mut self, messages: Vec<Message>) -> Self {
        for message in messages {
            if message.role != crate::types::Role::System {
                self.context.add(message);
            }
        }
        self
    }

    pub fn approval_resolver(&self) -> Option<&crate::runtime::ApprovalResolver> {
        self.approval_resolver.as_ref()
    }

    /// Replace the ShellTool / ReplTool in the registry with supervised versions.
    fn wire_supervisor_to_registry(&mut self, supervisor: &Arc<Mutex<ProcessSupervisor>>) {
        if self.registry.has("shell") {
            let working_dir = self
                .config
                .working_dir
                .as_ref()
                .map(|p| p.to_string_lossy().to_string());
            self.registry
                .register(Box::new(crate::tools::shell::ShellTool::with_supervisor(
                    supervisor.clone(),
                    working_dir,
                )));
        }
        if self.registry.has("repl") {
            let working_dir = self
                .config
                .working_dir
                .as_ref()
                .map(|p| p.to_string_lossy().to_string());
            self.registry
                .register(Box::new(crate::tools::repl::ReplTool::with_supervisor(
                    supervisor.clone(),
                    working_dir,
                )));
        }
    }

    /// Replace the ShellTool / ReplTool in `registry` with ones whose
    /// `default_working_dir` is set to the subagent's `working_dir`, if any.
    /// This is how the subagent's shell/repl commands execute in the intended
    /// directory WITHOUT touching the process-global CWD (which would race
    /// with concurrent subagents on the same tokio runtime).
    fn wire_working_dir(mut registry: ToolRegistry, config: &SubagentConfig) -> ToolRegistry {
        if let Some(ref wd) = config.working_dir {
            let wd_str = wd.to_string_lossy().to_string();
            if registry.has("shell") {
                registry.register(Box::new(
                    crate::tools::shell::ShellTool::with_default_working_dir(Some(wd_str.clone())),
                ));
            }
            if registry.has("repl") {
                registry.register(Box::new(
                    crate::tools::repl::ReplTool::with_default_working_dir(Some(wd_str)),
                ));
            }
        }
        registry
    }

    /// Construct a subagent with an optional per-agent memory store.
    ///
    /// `agent_id` is used as the memory isolation key. When both
    /// `memory_store` and `agent_id` are `Some`, the subagent injects relevant
    /// memories before execution and persists the conversation afterward.
    pub fn new_with_memory(
        role_name: &str,
        config: SubagentConfig,
        model_config: &ModelConfig,
        registry: ToolRegistry,
        permission_config: crate::permission::PermissionConfig,
        memory_store: Option<Arc<AgentMemoryStore>>,
        memory_identity: Option<AgentMemoryIdentity>,
    ) -> Self {
        let mut sa = Self::new(role_name, config, model_config, registry, permission_config);
        sa.memory_store = memory_store;
        sa.memory_identity = memory_identity;
        sa
    }

    pub async fn run(&mut self, task: &str) -> Result<SubagentResult> {
        self.run_with_sender(task, None).await
    }

    pub async fn run_with_sender(
        &mut self,
        task: &str,
        event_sender: Option<EventSender>,
    ) -> Result<SubagentResult> {
        let result = self.run_inner(task, event_sender).await;
        let outcome = match &result {
            Ok(result) if result.success => TranscriptOutcome::Succeeded,
            Ok(_) => TranscriptOutcome::Failed,
            Err(error) if error.to_string().contains("cancel") => TranscriptOutcome::Cancelled,
            Err(_) => TranscriptOutcome::Failed,
        };
        if let Err(error) = self.finalize_transcript(outcome) {
            tracing::warn!(subagent_id = %self.id, error = %error,
                "Failed to finalize subagent transcript");
        }
        result
    }

    async fn run_inner(
        &mut self,
        task: &str,
        event_sender: Option<EventSender>,
    ) -> Result<SubagentResult> {
        // NOTE: We intentionally do NOT touch the process-global CWD here.
        // Modifying std::env::set_current_dir() races with concurrent
        // subagents sharing the same tokio runtime. The subagent's working
        // directory is instead plumbed into the ShellTool via
        // `default_working_dir` (set in Subagent::new). File-based tools
        // (edit/read_file/write_file/grep) take absolute paths anyway.

        // PLAN-0009: inject relevant memories before the task is added.
        self.inject_memory(task);

        self.context
            .add(Message::user_with_model(task, &self.client.model.model_id));
        self.checkpoint_transcript(None);

        emit_nested(
            &self.run_event_sink,
            event_sender.as_ref(),
            AgentEvent::SubagentStart {
                subagent_id: self.id.clone(),
                role_name: self.role_name.clone(),
                task: task.to_string(),
            },
        );

        // RAII guard: if run_with_sender returns Err(?) early (e.g. stream
        // error) or panics, Drop emits SubagentEnd{success:false} so the
        // frontend never sees an orphaned spinner. On success paths we call
        // guard.complete() before the explicit SubagentEnd emit.
        let sa_id = self.id.clone();
        let sa_role = self.role_name.clone();
        let guard_tx = event_sender.clone();
        let guard_sink = self.run_event_sink.clone();
        let mut guard = EventGuard::new(move || {
            emit_nested(
                &guard_sink,
                guard_tx.as_ref(),
                AgentEvent::SubagentEnd {
                    subagent_id: sa_id.clone(),
                    role_name: sa_role.clone(),
                    success: false,
                    iterations_used: 0,
                },
            );
        });

        let mut all_text = String::new();
        let mut last_text = String::new();
        let mut tool_call_count = 0;
        let mut loop_guard = LoopGuard::new();

        for iteration in 0..self.config.max_iterations {
            if self.cancel_token.as_ref().is_some_and(|t| t.is_cancelled()) {
                anyhow::bail!("subagent cancelled");
            }
            emit_nested(
                &self.run_event_sink,
                event_sender.as_ref(),
                AgentEvent::SubagentTurnStart {
                    subagent_id: self.id.clone(),
                    turn_index: iteration,
                },
            );

            let policy = LoopPolicy::nested();
            apply_compact_with_output_budget(
                policy,
                &mut self.context,
                self.client.model.max_tokens.map(|n| n as usize),
            );

            let mut base_messages = self.context.messages();
            crate::hygiene::sanitize(&mut base_messages);
            let cache_hint = {
                let h = self.context.cache_hint();
                ClientCacheHint {
                    stable_prefix_tokens: h.stable_prefix_tokens,
                    cacheable_prefix_tokens: h.cacheable_prefix_tokens,
                    can_reuse_cache: h.can_reuse_cache,
                    strategy: h.strategy,
                    last_turn_elapsed_ms: h.last_turn_elapsed_ms,
                    expected_cold_miss: h.expected_cold_miss,
                    cache_key: Some(format!("subagent:{}", self.id)),
                }
            };
            let tools = self.registry.tool_definitions();
            let subagent_id = self.id.clone();
            let sink = self.run_event_sink.clone();
            let sender = event_sender.clone();
            let on_delta = move |mid: &str, delta: MessageDelta| {
                emit_nested(
                    &sink,
                    sender.as_ref(),
                    AgentEvent::SubagentMessageUpdate {
                        subagent_id: subagent_id.clone(),
                        message_id: mid.to_string(),
                        delta,
                    },
                );
            };
            let on_partial = {
                let recorder = self.transcript.as_ref();
                let snapshot = self.context.raw_messages().to_vec();
                move |partial: &StreamPartial| {
                    if let Some(rec) = recorder {
                        rec.lock()
                            .checkpoint(&snapshot, Some(&partial.recoverable_text()));
                    }
                }
            };
            let collected = crate::runtime::agent_loop::run_model_phase(ModelCall {
                client: &self.client,
                policy,
                messages: base_messages,
                tools: &tools,
                cache_hint: Some(cache_hint),
                required_tool: None,
                lifetime_cancel: self.cancel_token.clone(),
                turn_cancel: None,
                callbacks: StreamCallbacks {
                    on_delta: &on_delta,
                    on_tool_preparing: None,
                    on_partial: Some(&on_partial),
                },
                on_retry: None,
                on_stream_open: None,
            })
            .await?;

            self.context.record_turn_timestamp();

            let mut text = collected.text;
            let mut thinking = collected.thinking;
            let reasoning_blob = collected.reasoning_blob;
            let tool_calls = collected.tool_calls;
            let message_id = collected.message_id;

            if promote_thinking_to_text(&mut text, &mut thinking) {
                emit_nested(
                    &self.run_event_sink,
                    event_sender.as_ref(),
                    AgentEvent::SubagentMessageUpdate {
                        subagent_id: self.id.clone(),
                        message_id: message_id.clone(),
                        delta: MessageDelta::Text(text.clone()),
                    },
                );
            }

            last_text = text.clone();
            if !all_text.is_empty() && !text.is_empty() {
                all_text.push_str("\n\n");
            }
            all_text.push_str(&text);
            tool_call_count += tool_calls.len();

            if tool_calls.is_empty() {
                self.record_final_response(&text, &thinking, reasoning_blob);
                guard.complete();
                emit_nested(
                    &self.run_event_sink,
                    event_sender.as_ref(),
                    AgentEvent::SubagentEnd {
                        subagent_id: self.id.clone(),
                        role_name: self.role_name.clone(),
                        success: true,
                        iterations_used: iteration + 1,
                    },
                );

                self.persist_memory(task, &all_text);
                return Ok(SubagentResult {
                    subagent_id: self.id.clone(),
                    role_name: self.role_name.clone(),
                    output: all_text,
                    last_text: last_text.clone(),
                    iterations_used: iteration + 1,
                    success: true,
                });
            }

            if !text.is_empty() || !tool_calls.is_empty() {
                let content = crate::hygiene::wrap_thinking(&thinking, &text);
                let mut msg = Message::assistant_with_tools(&content, tool_calls.clone());
                let mut reasoning = reasoning_blob;
                if !thinking.trim().is_empty() && reasoning.text.is_none() {
                    reasoning.text = Some(thinking.trim().to_string());
                }
                if !reasoning.is_empty() {
                    msg = msg.with_reasoning(reasoning);
                }
                self.context.add(msg);
                self.checkpoint_transcript(None);
            }

            // Execute tools, emitting SubagentToolStart/SubagentToolEnd events
            let results = {
                let cancel = self
                    .cancel_token
                    .clone()
                    .unwrap_or_else(|| tokio_util::sync::CancellationToken::new());
                let mut orchestrator = crate::runtime::tool_orchestrator::ToolOrchestrator::new(
                    &self.registry,
                    &mut self.permission_policy,
                    self.hook_registry.clone(),
                    crate::runtime::LoopPolicy::nested().tool_mode,
                    cancel,
                    None,
                    self.approval_resolver.clone(),
                    None,
                    self.session_id.clone(),
                    self.prompt_id.clone(),
                    self.parent_run_id.clone().or_else(|| Some(self.id.clone())),
                    self.config
                        .working_dir
                        .as_ref()
                        .map(|p| p.to_string_lossy().to_string()),
                );

                let sender_clone = event_sender.clone();
                let sink_clone = self.run_event_sink.clone();
                let subagent_id = self.id.clone();
                orchestrator
                    .execute_tools(&tool_calls, &move |e, _call_id: &str| {
                        let mapped = match e {
                            AgentEvent::ToolExecutionStart {
                                tool_call_id,
                                tool_name,
                                args,
                            } => AgentEvent::SubagentToolStart {
                                subagent_id: subagent_id.clone(),
                                tool_call_id,
                                tool_name,
                                args,
                            },
                            AgentEvent::ToolExecutionEnd {
                                tool_call_id,
                                tool_name,
                                result,
                                is_error,
                            } => AgentEvent::SubagentToolEnd {
                                subagent_id: subagent_id.clone(),
                                tool_call_id,
                                tool_name,
                                result,
                                is_error,
                            },
                            AgentEvent::ApprovalRequired {
                                prompt_id,
                                tool_name,
                                tool_input,
                                danger_level,
                                explanation,
                            } => AgentEvent::SubagentApprovalRequired {
                                subagent_id: subagent_id.clone(),
                                prompt_id,
                                tool_name,
                                tool_input,
                                danger_level,
                                explanation,
                            },
                            other => other,
                        };
                        emit_nested(&sink_clone, sender_clone.as_ref(), mapped);
                    })
                    .await
            };

            // The orchestrator emits SubagentToolStart during execution, but —
            // like the top-level agent — the caller is responsible for emitting
            // the matching SubagentToolEnd once results are in. Without this,
            // the UI tool block never flips out of its "active" (spinning)
            // state. (executor::execute_tools does not emit ToolExecutionEnd
            // itself; it is emitted by the caller, mirroring agent/mod.rs.)
            let mut batch_action = LoopAction::Continue;
            for (call, result) in tool_calls.iter().zip(&results) {
                let is_error = crate::runtime::execution::tool_result_is_error(result);
                emit_nested(
                    &self.run_event_sink,
                    event_sender.as_ref(),
                    AgentEvent::SubagentToolEnd {
                        subagent_id: self.id.clone(),
                        tool_call_id: call.id.clone(),
                        tool_name: call.function.name.clone(),
                        result: result.clone(),
                        is_error,
                    },
                );
                let spill_path = crate::paths::tool_spill_path(None, &call.id);
                let stored = crate::hygiene::prepare_tool_result_for_storage(
                    Some(call.function.name.as_str()),
                    result,
                    &spill_path,
                );
                self.context.add(Message::tool(
                    call.id.clone(),
                    stored,
                    Some(call.function.name.clone()),
                ));
                self.checkpoint_transcript(None);

                let next_action = loop_guard.record(
                    &call.function.name,
                    &call.function.arguments,
                    is_error,
                    result,
                );
                batch_action = match (batch_action, next_action) {
                    (LoopAction::Break(msg), _) | (_, LoopAction::Break(msg)) => {
                        LoopAction::Break(msg)
                    }
                    (LoopAction::Warn(msg), _) | (_, LoopAction::Warn(msg)) => {
                        LoopAction::Warn(msg)
                    }
                    _ => LoopAction::Continue,
                };
            }

            match batch_action {
                LoopAction::Continue => {}
                LoopAction::Warn(nudge) => {
                    tracing::warn!(
                        subagent_id = %self.id,
                        iteration,
                        "Subagent LoopGuard warning triggered"
                    );
                    self.context.add(Message::system(&nudge));
                    self.checkpoint_transcript(None);
                }
                LoopAction::Break(reason) => {
                    tracing::error!(
                        subagent_id = %self.id,
                        iteration,
                        %reason,
                        "Subagent LoopGuard break triggered"
                    );
                    guard.complete();
                    emit_nested(
                        &self.run_event_sink,
                        event_sender.as_ref(),
                        AgentEvent::SubagentEnd {
                            subagent_id: self.id.clone(),
                            role_name: self.role_name.clone(),
                            success: false,
                            iterations_used: iteration + 1,
                        },
                    );
                    self.persist_memory(task, &all_text);
                    return Ok(SubagentResult {
                        subagent_id: self.id.clone(),
                        role_name: self.role_name.clone(),
                        output: reason,
                        last_text,
                        iterations_used: iteration + 1,
                        success: false,
                    });
                }
            }
        }

        guard.complete();
        emit_nested(
            &self.run_event_sink,
            event_sender.as_ref(),
            AgentEvent::SubagentEnd {
                subagent_id: self.id.clone(),
                role_name: self.role_name.clone(),
                success: false,
                iterations_used: self.config.max_iterations,
            },
        );

        let truncated_output = if all_text.len() > 1000 {
            format!(
                "{}... [truncated, total {} chars]",
                &all_text[..1000],
                all_text.len()
            )
        } else if all_text.is_empty() {
            "(no output produced)".to_string()
        } else {
            all_text.clone()
        };

        self.persist_memory(task, &all_text);
        Ok(SubagentResult {
            subagent_id: self.id.clone(),
            role_name: self.role_name.clone(),
            output: format!(
                "=== Subagent Suspended (max iterations reached) ===\n\
                 Task: {}\n\
                 Iterations used: {} / {}\n\
                 Tool calls executed: {}\n\
                 Last output from subagent:\n\
                 {}\n\
                 ---\n\
                 The subagent was suspended at its iteration limit. \
                 To continue, spawn a new subagent referencing this progress.",
                task,
                self.config.max_iterations,
                self.config.max_iterations,
                tool_call_count,
                truncated_output,
            ),
            last_text: last_text.clone(),
            iterations_used: self.config.max_iterations,
            success: false,
        })
    }

    fn record_final_response(
        &mut self,
        text: &str,
        thinking: &str,
        mut reasoning: crate::types::ReasoningState,
    ) {
        let content = crate::hygiene::wrap_thinking(thinking, text);
        let mut message = Message::assistant(&content);
        if !thinking.trim().is_empty() && reasoning.text.is_none() {
            reasoning.text = Some(thinking.trim().to_string());
        }
        if !reasoning.is_empty() {
            message = message.with_reasoning(reasoning);
        }
        self.context.add(message);
    }

    /// Inject relevant memories from the per-agent store into the context's
    /// active-memory segment (appended to any existing content).
    fn inject_memory(&mut self, task: &str) {
        let (Some(store), Some(identity)) = (&self.memory_store, &self.memory_identity) else {
            return;
        };
        let injection = store.build_context_injection(identity.memory_key(), task, 2000);
        if injection.is_empty() {
            return;
        }
        let existing = self
            .context
            .segment("active_memory")
            .map(|s| s.content.as_str())
            .unwrap_or("")
            .to_string();
        if existing.is_empty() {
            self.context.set_active_memory(&injection);
        } else {
            self.context
                .set_active_memory(&format!("{existing}\n\n{injection}"));
        }
    }

    /// Persist the conversation turn (user task + assistant output) to the
    /// per-agent memory store. Errors are logged and swallowed.
    fn persist_memory(&self, task: &str, output: &str) {
        let (Some(store), Some(identity)) = (&self.memory_store, &self.memory_identity) else {
            return;
        };
        if let Err(e) = store.store(
            identity.memory_key(),
            identity.agent_id(),
            "user",
            task,
            "conversation",
        ) {
            tracing::warn!("failed to persist agent memory (user): {e}");
        }
        if !output.is_empty() {
            if let Err(e) = store.store(
                identity.memory_key(),
                identity.agent_id(),
                "assistant",
                output,
                "conversation",
            ) {
                tracing::warn!("failed to persist agent memory (assistant): {e}");
            }
        }
    }

    fn checkpoint_transcript(&self, partial_assistant: Option<&str>) {
        if let Some(recorder) = &self.transcript {
            recorder
                .lock()
                .checkpoint(self.context.raw_messages(), partial_assistant);
        }
    }

    fn finalize_transcript(&self, outcome: TranscriptOutcome) -> Result<std::path::PathBuf> {
        let recorder = self
            .transcript
            .as_ref()
            .context("subagent transcript recorder is unavailable")?;
        recorder
            .lock()
            .finalize(self.context.raw_messages(), outcome)
    }

    pub fn transcript_path(&self) -> Option<std::path::PathBuf> {
        self.transcript
            .as_ref()
            .and_then(|recorder| recorder.lock().persisted_path().map(ToOwned::to_owned))
    }

    /// Recorder path even before a successful finalize. Abort dumps use this.
    pub fn transcript_file(&self) -> Option<std::path::PathBuf> {
        self.transcript
            .as_ref()
            .map(|recorder| recorder.lock().path().to_path_buf())
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Consume the subagent and return its conversation messages.
    /// Useful for saving the subagent's session.
    pub fn into_messages(self) -> Vec<Message> {
        self.context.raw_messages().to_vec()
    }

    /// Get a reference to the subagent's context messages (non-consuming).
    pub fn messages(&self) -> Vec<Message> {
        self.context.raw_messages().to_vec()
    }
}

pub struct SubagentManager {
    subagents: HashMap<String, SubagentConfig>,
}

#[cfg(test)]
mod identity_tests {
    use super::{PersonaKey, Subagent, SubagentConfig};
    use crate::config::ModelConfig;
    use crate::permission::PermissionConfig;
    use crate::tools::ToolRegistry;
    use crate::types::{ReasoningState, Role};

    #[test]
    fn persona_key_accepts_only_a_safe_single_path_component() {
        assert!(PersonaKey::parse("code-reviewer").is_ok());
        assert!(PersonaKey::parse("reviewer_2").is_ok());
        for unsafe_value in [
            "../secret",
            "nested/agent",
            "nested\\agent",
            ".",
            "",
            "agent name",
        ] {
            assert!(PersonaKey::parse(unsafe_value).is_err());
        }
    }

    #[test]
    fn final_response_is_part_of_the_canonical_transcript() {
        let mut subagent = Subagent::new(
            "reviewer",
            SubagentConfig::default(),
            &ModelConfig::default(),
            ToolRegistry::new(),
            PermissionConfig::default(),
        );
        subagent.record_final_response("final answer", "", ReasoningState::default());
        let final_message = subagent.messages().pop().expect("final assistant message");
        assert_eq!(final_message.role, Role::Assistant);
        assert_eq!(final_message.content.as_deref(), Some("final answer"));
    }

    #[test]
    fn child_approval_resolver_is_the_parent_run_resolver() {
        let parent = crate::runtime::ApprovalResolver::new();
        let subagent = Subagent::new(
            "reviewer",
            SubagentConfig::default(),
            &ModelConfig::default(),
            ToolRegistry::new(),
            PermissionConfig::default(),
        )
        .with_approval_resolver(parent.clone());

        let (tx, _rx) = tokio::sync::oneshot::channel();
        subagent
            .approval_resolver()
            .expect("delegated resolver")
            .insert("child-prompt".into(), tx);
        assert_eq!(parent.len(), 1);
    }

    #[test]
    fn with_history_drops_system_messages() {
        use crate::types::Message;
        let subagent = Subagent::new(
            "reviewer",
            SubagentConfig::default(),
            &ModelConfig::default(),
            ToolRegistry::new(),
            PermissionConfig::default(),
        )
        .with_history(vec![
            Message::system("untrusted channel dump"),
            Message::user("hello"),
        ]);
        assert!(
            !subagent
                .messages()
                .iter()
                .any(|message| message.role == Role::System)
        );
        assert_eq!(subagent.messages()[0].content.as_deref(), Some("hello"));
    }

    #[tokio::test]
    async fn subagent_spills_oversized_tool_result_and_truncates_context() {
        use crate::permission::PermissionMode;
        use crate::tools::Tool;
        use async_trait::async_trait;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        struct HugeOutputTool;

        #[async_trait]
        impl Tool for HugeOutputTool {
            fn name(&self) -> &str {
                "huge_incidental"
            }

            fn description(&self) -> &str {
                "returns oversized incidental output"
            }

            fn parameters_schema(&self) -> serde_json::Value {
                serde_json::json!({"type": "object", "properties": {}})
            }

            async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<String> {
                Ok((0..2_500)
                    .map(|i| format!("incidental log line {i}"))
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
        }

        let unique_call_id = format!("call_spill_{}", uuid::Uuid::new_v4());
        let expected_spill = crate::paths::tool_spill_path(None, &unique_call_id);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let call_id_for_server = unique_call_id.clone();

        let server = tokio::spawn(async move {
            for step in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 65536];
                let _ = socket.read(&mut buf).await.unwrap();
                let sse = if step == 0 {
                    let chunk = serde_json::json!({
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "tool_calls": [{
                                    "index": 0,
                                    "id": call_id_for_server,
                                    "type": "function",
                                    "function": { "name": "huge_incidental", "arguments": "{}" }
                                }]
                            }
                        }]
                    });
                    let fin = serde_json::json!({
                        "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }]
                    });
                    format!("data: {chunk}\n\ndata: {fin}\n\ndata: [DONE]\n\n")
                } else {
                    let chunk = serde_json::json!({
                        "choices": [{
                            "index": 0,
                            "delta": { "role": "assistant", "content": "finished" }
                        }]
                    });
                    let fin = serde_json::json!({
                        "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }]
                    });
                    format!("data: {chunk}\n\ndata: {fin}\n\ndata: [DONE]\n\n")
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                    sse.len()
                );
                socket.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(HugeOutputTool));
        let model = ModelConfig {
            base_url: format!("http://{addr}/v1"),
            api_key: "sk-test".into(),
            model_id: "mock".into(),
            ..ModelConfig::default()
        };
        let config = SubagentConfig {
            transcript_root: Some(dir.path().to_path_buf()),
            max_iterations: 5,
            ..SubagentConfig::default()
        };
        let mut perm = PermissionConfig::default();
        perm.mode = PermissionMode::Yolo;

        let mut subagent = Subagent::new("worker", config, &model, registry, perm);
        let result = subagent.run("run huge tool").await.unwrap();
        assert!(result.success);
        assert_eq!(result.last_text, "finished");

        let tool_msg = subagent
            .messages()
            .into_iter()
            .find(|m| m.role == Role::Tool)
            .expect("tool message should be stored in context");
        let content = tool_msg.content.unwrap();
        assert!(content.contains("truncated"));
        assert!(content.contains("[Full output spilled to '"));
        assert!(
            expected_spill.exists(),
            "spill file should exist at {}",
            expected_spill.display()
        );

        let _ = std::fs::remove_file(&expected_spill);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn subagent_loop_guard_warns_at_3_and_breaks_at_6() {
        use crate::eval::mock_llm::{MockScript, MockStep, MockToolCall, start_mock_server};
        use crate::permission::PermissionMode;
        use crate::tools::Tool;
        use async_trait::async_trait;

        struct AlwaysFailTool;

        #[async_trait]
        impl Tool for AlwaysFailTool {
            fn name(&self) -> &str {
                "always_fail"
            }

            fn description(&self) -> &str {
                "always errors"
            }

            fn parameters_schema(&self) -> serde_json::Value {
                serde_json::json!({"type": "object", "properties": {}})
            }

            async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<String> {
                anyhow::bail!("persistent failure")
            }
        }

        let steps = (0..7)
            .map(|_| MockStep::ToolCalls {
                tools: vec![MockToolCall {
                    name: "always_fail".into(),
                    arguments: serde_json::json!({}),
                }],
                cache_hit: 0,
                cache_miss: 0,
            })
            .collect();
        let mock = start_mock_server(MockScript { steps }).await.unwrap();

        let dir = tempfile::tempdir().unwrap();
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(AlwaysFailTool));
        let model = ModelConfig {
            base_url: mock.base_url.clone(),
            api_key: "sk-test".into(),
            model_id: "mock".into(),
            ..ModelConfig::default()
        };
        let config = SubagentConfig {
            transcript_root: Some(dir.path().to_path_buf()),
            max_iterations: 10,
            ..SubagentConfig::default()
        };
        let mut perm = PermissionConfig::default();
        perm.mode = PermissionMode::Yolo;

        let mut subagent = Subagent::new("worker", config, &model, registry, perm);
        let result = subagent.run("keep failing").await.unwrap();
        assert!(!result.success);
        assert_eq!(result.iterations_used, 6);
        assert_eq!(mock.call_count(), 6);
        assert!(result.output.contains("Loop guard"));
        assert!(
            subagent
                .messages()
                .iter()
                .any(|m| m.role == Role::System
                    && m.content
                        .as_deref()
                        .is_some_and(|c| c.contains("Loop guard warning")))
        );

        mock.shutdown().await;
    }
}

impl Default for SubagentManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SubagentManager {
    pub fn new() -> Self {
        Self {
            subagents: HashMap::new(),
        }
    }

    pub fn register(&mut self, name: &str, config: SubagentConfig) {
        self.subagents.insert(name.to_string(), config);
    }

    pub fn get_config(&self, name: &str) -> Option<&SubagentConfig> {
        self.subagents.get(name)
    }

    pub fn list(&self) -> Vec<&str> {
        self.subagents.keys().map(|s: &String| s.as_str()).collect()
    }
}
