use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::{
    memory::storage::Storage,
    mode::AgentMode,
    permission::PermissionConfig,
    runtime::{Brain, supervisor::ProcessSupervisor},
    session::SessionManager,
    skills::SkillManager,
    subagent::Subagent,
    tools::{
        ToolRegistry,
        subagent::{ApprovalRouting, re_wire_subagent_tools_with_skills},
    },
    types::EventSender,
};

use super::{AgentDef, AgentHistoryEntry, AgentMemoryStore};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CustomAgentContextMode {
    #[default]
    Fresh,
    ResumeSession,
    Projected,
}

#[derive(Clone)]
pub struct CustomAgentRunner {
    storage: Storage,
    brain: Arc<Brain>,
    session_manager: Arc<SessionManager>,
}

pub struct CustomAgentInvocation {
    /// Frozen definition for this invocation. Callers that need durable
    /// execution persist this snapshot in their run manifest before invoking.
    pub agent: AgentDef,
    pub input: String,
    pub session_id: String,
    pub working_dir: Option<String>,
    pub workflow_run_id: Option<String>,
    pub trigger: String,
    pub permission_config: PermissionConfig,
    pub approval_resolver: Option<crate::runtime::ApprovalResolver>,
    pub cancel_token: CancellationToken,
    pub event_tx: Option<EventSender>,
    pub subagent_depth: u8,
    /// Whether this invocation is an isolated activity or the next turn in a
    /// durable agent conversation.
    pub context_mode: CustomAgentContextMode,
    /// UI-facing provenance attached to the newly persisted user turn. It is
    /// not exposed as provider metadata during execution.
    pub input_metadata: Option<serde_json::Value>,
    /// Whether to record this invocation in saved-agent history.
    pub record_history: bool,
    /// Trusted runtime guidance appended to the agent's system prompt. User
    /// content must remain in `input`; callers must never copy raw user text here.
    pub orchestration_context: Option<String>,
    /// Durable swarm context; when present, native coordination tools are injected.
    pub swarm_context: Option<crate::SwarmToolContext>,
    /// Native Channel collaboration tools (`handoff_to`, `pass_turn`, `update_room_board`).
    pub channel_tool_context: Option<crate::ChannelToolContext>,
    /// When `context_mode` is `Projected`, these messages are the turn input.
    pub projected_messages: Option<Vec<crate::types::Message>>,
    /// Runtime-owned static Channel identity. Merged into the agent system prompt;
    /// never passed through `Subagent::with_history()`.
    pub projected_system_context: Option<String>,
    /// Dynamic per-turn Channel context (room board, run budget, recalled memory,
    /// round progress, human interjections). Prepended to the turn's user input
    /// so the system prompt prefix stays KV-Cache warm across turns.
    pub projected_trailing_context: Option<String>,
}

/// Merge runtime-owned Channel identity into the agent system prompt.
/// Do not use this for untrusted history system messages.
pub fn merge_trusted_runtime_context(system_prompt: &mut String, trusted: Option<&str>) {
    let Some(trusted) = trusted.map(str::trim).filter(|value| !value.is_empty()) else {
        return;
    };
    if system_prompt.contains(trusted) {
        return;
    }
    system_prompt.push_str("\n\n");
    system_prompt.push_str(trusted);
}

/// Prompt the runner would send after merging trusted Channel context and
/// dropping history system messages the same way `Subagent::with_history` does.
#[derive(Debug, Clone)]
pub struct AssembledProjectedRequest {
    pub system_prompt: String,
    pub history: Vec<crate::types::Message>,
}

pub fn assemble_projected_request(
    persona: &str,
    trusted_system_context: Option<&str>,
    orchestration: Option<&str>,
    history: Vec<crate::types::Message>,
) -> AssembledProjectedRequest {
    let mut system_prompt = persona.to_string();
    if trusted_system_context
        .map(str::trim)
        .is_some_and(|value| !value.is_empty())
    {
        system_prompt.push_str("\n\n");
        system_prompt.push_str(crate::COLLABORATION_CONTRACT);
    }
    merge_trusted_runtime_context(&mut system_prompt, trusted_system_context);
    if let Some(context) = orchestration
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        system_prompt.push_str("\n\n");
        system_prompt.push_str(context);
    }
    AssembledProjectedRequest {
        system_prompt,
        history: history
            .into_iter()
            .filter(|message| message.role != crate::types::Role::System)
            .collect(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomAgentRunResult {
    pub output: String,
    pub success: bool,
    pub iterations_used: usize,
    pub transcript_ref: Option<String>,
    pub model_used: String,
    #[serde(default)]
    pub token_input: u64,
    #[serde(default)]
    pub token_output: u64,
    #[serde(default)]
    pub latency_ms: u64,
    #[serde(default)]
    pub messages: Vec<crate::types::Message>,
}

struct AgentRunHistoryGuard {
    storage: Storage,
    entry: AgentHistoryEntry,
    runtime_id: Option<String>,
    transcript_file: Option<std::path::PathBuf>,
    started: std::time::Instant,
    finished: bool,
    enabled: bool,
}

impl AgentRunHistoryGuard {
    fn set_runtime(&mut self, runtime_id: String, transcript_file: Option<std::path::PathBuf>) {
        self.runtime_id = Some(runtime_id);
        self.transcript_file = transcript_file;
    }

    fn finish(&mut self) {
        self.finished = true;
    }
}

impl Drop for AgentRunHistoryGuard {
    fn drop(&mut self) {
        if self.finished || !self.enabled {
            return;
        }
        let recovery = self
            .runtime_id
            .as_ref()
            .and_then(|runtime_id| {
                self.transcript_file
                    .clone()
                    .or_else(|| {
                        crate::subagent::transcript::TranscriptRecorder::default_path(runtime_id)
                            .ok()
                    })
                    .filter(|path| path.exists())
                    .map(|path| {
                        format!(
                            "Runtime ID: {runtime_id}\nPartial transcript: {}",
                            path.display()
                        )
                    })
            })
            .unwrap_or_else(|| "Partial transcript could not be persisted".to_string());
        self.entry.output = format!("Custom agent was cancelled or aborted\n\n{recovery}");
        self.entry.success = false;
        self.entry.process_time_ms = self.started.elapsed().as_millis() as i64;
        // Avoid blocking a Tokio worker thread on SQLite I/O inside Drop.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let storage = self.storage.clone();
            let entry = self.entry.clone();
            handle.spawn_blocking(move || {
                let _ = super::history::record(&storage, &entry);
            });
        } else {
            let _ = super::history::record(&self.storage, &self.entry);
        }
    }
}

impl CustomAgentRunner {
    pub fn new(storage: Storage, brain: Arc<Brain>, session_manager: Arc<SessionManager>) -> Self {
        Self {
            storage,
            brain,
            session_manager,
        }
    }

    pub async fn run(&self, invocation: CustomAgentInvocation) -> Result<CustomAgentRunResult> {
        let CustomAgentInvocation {
            agent,
            input,
            session_id,
            mut working_dir,
            workflow_run_id,
            trigger,
            permission_config,
            approval_resolver,
            cancel_token,
            event_tx,
            subagent_depth,
            context_mode,
            input_metadata,
            record_history,
            orchestration_context,
            swarm_context,
            channel_tool_context,
            projected_messages,
            projected_system_context,
            projected_trailing_context,
        } = invocation;

        let model_config = super::build_model_config(&agent, &self.brain.config);

        let (restored_full_messages, restored_model_window, session_cwd) = match context_mode {
            CustomAgentContextMode::Projected => {
                let msgs = projected_messages.unwrap_or_default();
                (
                    msgs.clone(),
                    msgs,
                    working_dir.clone().unwrap_or_default(),
                )
            }
            CustomAgentContextMode::ResumeSession => {
                let sm = self.session_manager.clone();
                let sid = session_id.clone();
                let active_model_id = model_config.model_id.clone();
                let (restored, checkpoint) = tokio::task::spawn_blocking(move || -> Result<_> {
                    let restored = sm.resume(&sid)?;
                    let checkpoint = if let Some(ref session) = restored {
                        sm.load_model_window_checkpoint(&sid, &session.messages, &active_model_id)
                            .ok()
                            .flatten()
                    } else {
                        None
                    };
                    Ok((restored, checkpoint))
                })
                .await
                .context("resume custom agent session task failed")??;
                let session_cwd = restored
                    .as_ref()
                    .map(|session| session.meta.cwd.clone())
                    .unwrap_or_default();
                if swarm_context.is_none() && working_dir.is_none() {
                    working_dir = restored.as_ref().map(|session| session.meta.cwd.clone());
                }
                let full = restored.map(|session| session.messages).unwrap_or_default();
                let window = checkpoint.unwrap_or_else(|| full.clone());
                (full, window, session_cwd)
            }
            CustomAgentContextMode::Fresh => (Vec::new(), Vec::new(), String::new()),
        };
        let is_swarm_turn = swarm_context.is_some();
        if is_swarm_turn {
            working_dir = Some(require_swarm_working_dir(working_dir.as_deref())?);
        }

        let mut subagent_config = super::build_subagent_config(&agent);
        let effective_skills = if let Some(ref skill_manager) = self.brain.skill_manager {
            skill_manager
                .lock()
                .resolve_subagent_skills(&agent.skills, Some(&session_id))
        } else {
            agent.skills.clone()
        };
        subagent_config.skills = effective_skills.clone();

        // Prepend a clean self-awareness identity card (name, description, bound skills,
        // team channels, and built-in self tools) so every agent knows who it is.
        let agent_channels = super::list_agent_channels(&self.storage, &agent.id);
        let identity_block = super::format_agent_identity_block(
            &agent,
            &effective_skills,
            &agent_channels,
            agent.memory_enabled > 0,
        );
        if subagent_config.system_prompt.trim().is_empty() {
            subagent_config.system_prompt = identity_block;
        } else {
            subagent_config.system_prompt = format!(
                "{identity_block}\n\n{}",
                subagent_config.system_prompt
            );
        }

        // Inject shared read-only global user profile (`~/.agverse/agverse.md`) plus
        // this agent's own curated persona notebook (`~/.agverse/agents/<id>/memory.md`).
        let global_profile =
            std::fs::read_to_string(crate::paths::get_global_agverse_md_path()).ok();
        let agent_memory_path = crate::paths::agent_memory_md_path(&agent.id);
        let own_memory = if agent.memory_enabled > 0 {
            super::read_agent_memory_at(&agent_memory_path).ok()
        } else {
            None
        };
        let memory_prompt = super::format_agent_memory_prompt(
            global_profile.as_deref(),
            own_memory.as_deref(),
            agent.memory_enabled > 0,
        );
        if !memory_prompt.is_empty() {
            if !subagent_config.system_prompt.trim().is_empty() {
                subagent_config.system_prompt.push_str("\n\n");
            }
            subagent_config.system_prompt.push_str(&memory_prompt);
        }
        subagent_config.working_dir = working_dir.clone().map(Into::into);
        if let Some(ref wd) = subagent_config.working_dir {
            subagent_config.transcript_root = Some(crate::paths::transcripts_dir_for_workspace(wd));
        }
        if projected_system_context
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
        {
            let is_direct_room = projected_system_context
                .as_deref()
                .is_some_and(|value| value.contains("direct 1:1 conversation"));
            let skip_work_contract = is_direct_room
                || orchestration_context
                    .as_deref()
                    .is_some_and(|value| value.contains("You are a member of a shared group channel."));
            if !skip_work_contract {
                subagent_config.system_prompt.push_str("\n\n");
                subagent_config
                    .system_prompt
                    .push_str(crate::COLLABORATION_CONTRACT);
            }
        }
        merge_trusted_runtime_context(
            &mut subagent_config.system_prompt,
            projected_system_context.as_deref(),
        );
        if let Some(context) = orchestration_context {
            subagent_config.system_prompt.push_str("\n\n");
            subagent_config.system_prompt.push_str(&context);
        }
        subagent_config.system_prompt = SkillManager::inject_skill_content_into(
            self.brain.skill_manager.as_ref(),
            &effective_skills,
            &subagent_config.system_prompt,
        );

        let supervisor = Arc::new(Mutex::new(ProcessSupervisor::new()));
        let mut registry = if agent.tools.is_empty() {
            self.brain.build_tool_registry(AgentMode::Build)
        } else {
            ToolRegistry::from_names(&agent.tools)
        };
        // Isolate custom agents from the main Chat's global recall/archival/core memory
        // so an agent can NEVER read unrelated normal/project Chat messages or mutate
        // global core memory. Custom agents use their own `get_my_history` and
        // `save_agent_note` tools instead.
        registry.remove_all(crate::tools::GLOBAL_CHAT_MEMORY_TOOLS);
        let approval_routing = approval_resolver
            .clone()
            .map(ApprovalRouting::Run)
            .unwrap_or(ApprovalRouting::LegacyScoped);
        re_wire_subagent_tools_with_skills(
            &mut registry,
            model_config.clone(),
            Some(self.session_manager.clone()),
            permission_config.clone(),
            Some(supervisor.clone()),
            Some(cancel_token.clone()),
            subagent_depth,
            self.brain.skill_manager.clone(),
            approval_routing,
            Some(self.brain.todo_lists.clone()),
        );
        if registry.has("shell") {
            registry.register(Box::new(crate::tools::shell::ShellTool::with_supervisor(
                supervisor.clone(),
                None,
            )));
        }
        if registry.has("repl") {
            registry.register(Box::new(crate::tools::repl::ReplTool::with_supervisor(
                supervisor.clone(),
                None,
            )));
        }
        SkillManager::sync_skill_scripts_for_skills(
            self.brain.skill_manager.as_ref(),
            &effective_skills,
            &mut registry,
            Some(supervisor.clone()),
        );
        if let Some(swarm_context) = swarm_context {
            crate::register_swarm_tools(&mut registry, swarm_context);
        }
        if let Some(channel_tool_context) = channel_tool_context {
            crate::register_channel_tools(&mut registry, channel_tool_context);
        }
        // Always equip custom agents with read-only access to their own activity history.
        super::register_agent_history_tool(
            &mut registry,
            self.storage.clone(),
            agent.id.clone(),
            agent.name.clone(),
        );
        if agent.memory_enabled > 0 {
            super::register_agent_memory_tool(
                &mut registry,
                agent.id.clone(),
                agent.name.clone(),
                agent_memory_path,
            );
        }

        let effective_input = match projected_trailing_context
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(trailing) => format!("<channel_turn_context>\n{trailing}\n</channel_turn_context>\n\n{input}"),
            None => input.clone(),
        };

        // Curated per-agent memory now lives in `~/.agverse/agents/<id>/memory.md`
        // (injected cleanly above and maintained via `save_agent_note`), rather than
        // auto-dumping raw chat/channel prompts into `agent_memory`.
        let memory: Option<Arc<AgentMemoryStore>> = None;
        let mut history_guard = AgentRunHistoryGuard {
            storage: self.storage.clone(),
            entry: AgentHistoryEntry {
                agent_id: agent.id.clone(),
                session_id: session_id.clone(),
                workflow_run_id: workflow_run_id.clone().unwrap_or_default(),
                trigger: trigger.clone(),
                input: input.clone(),
                model_used: model_config.model_id.clone(),
                ..Default::default()
            },
            runtime_id: None,
            transcript_file: None,
            started: std::time::Instant::now(),
            finished: false,
            enabled: record_history,
        };
        let mut subagent = Subagent::new_with_memory(
            &agent.name,
            subagent_config,
            &model_config,
            registry,
            permission_config,
            memory,
            Some(agent.memory_identity()),
        )
        .with_dual_history(restored_full_messages, restored_model_window)
        .with_runtime_scope(Some(session_id.clone()), None, workflow_run_id.clone())
        .with_owned_supervisor(supervisor.clone())
        .with_cancel_token(cancel_token);
        if let Some(resolver) = approval_resolver {
            subagent = subagent.with_approval_resolver(resolver);
        }

        let runtime_id = subagent.id().to_string();
        history_guard.set_runtime(runtime_id.clone(), subagent.transcript_file());
        let started = std::time::Instant::now();
        let run_result = subagent.run_with_sender(&effective_input, event_tx).await;
        // Belt-and-suspenders clean exit: ensure any process spawned through
        // runner-registered tools (e.g. skill scripts) is killed and reaped
        // even if an Arc<Mutex<ProcessSupervisor>> clone is held briefly.
        ProcessSupervisor::kill_all_and_reap(
            &supervisor,
            std::time::Duration::from_millis(500),
        )
        .await;
        let transcript_ref = subagent
            .transcript_path()
            .map(|path| path.display().to_string());
        let elapsed_ms = started.elapsed().as_millis() as i64;
        let result = match run_result {
            Ok(result) => result,
            Err(error) => {
                let recovery = transcript_ref
                    .as_ref()
                    .map(|path| format!("Partial transcript: {path}"))
                    .unwrap_or_else(|| "Partial transcript could not be persisted".to_string());
                history_guard.entry.output = format!("{error}\n\n{recovery}");
                history_guard.entry.success = false;
                history_guard.entry.process_time_ms = elapsed_ms;
                if record_history {
                    let entry = history_guard.entry.clone();
                    let storage = self.storage.clone();
                    tokio::task::spawn_blocking(move || super::history::record(&storage, &entry))
                        .await
                        .context("record custom agent failure task failed")??;
                }
                history_guard.finish();
                return Err(anyhow!("{error:#}\n\n{recovery}"));
            }
        };

        if context_mode == CustomAgentContextMode::ResumeSession {
            let mut full_arc_messages: Vec<Arc<crate::types::Message>> =
                subagent.full_arc_messages().to_vec();
            let model_window = subagent.messages();
            if let Some(metadata) = input_metadata
                && let Some(pos) = full_arc_messages
                    .iter()
                    .rposition(|message| message.role == crate::types::Role::User)
            {
                let mut patched = (*full_arc_messages[pos]).clone();
                patched.metadata = Some(metadata);
                full_arc_messages[pos] = Arc::new(patched);
            }
            let sm = self.session_manager.clone();
            let sid = session_id.clone();
            let save_cwd = if is_swarm_turn {
                session_cwd.clone()
            } else {
                working_dir.as_deref().unwrap_or("").to_string()
            };
            let save_model_id = model_config.model_id.clone();
            tokio::task::spawn_blocking(move || -> Result<()> {
                sm.save_with_checkpoint_arc(
                    Some(&sid),
                    &full_arc_messages,
                    &save_cwd,
                    &save_model_id,
                    &model_window,
                )?;
                Ok(())
            })
            .await
            .context("save custom agent session task failed")??;
        }

        history_guard.entry.output = match &transcript_ref {
            Some(path) => format!("{}\n\nTranscript: {path}", result.output),
            None => result.output.clone(),
        };
        history_guard.entry.iterations_used = result.iterations_used as u32;
        history_guard.entry.success = result.success;
        history_guard.entry.token_input = result.token_input as i64;
        history_guard.entry.token_output = result.token_output as i64;
        history_guard.entry.process_time_ms = elapsed_ms;
        if record_history {
            let entry = history_guard.entry.clone();
            let storage = self.storage.clone();
            tokio::task::spawn_blocking(move || super::history::record(&storage, &entry))
                .await
                .context("record custom agent history task failed")??;
        }
        history_guard.finish();

        Ok(CustomAgentRunResult {
            output: result.output,
            success: result.success,
            iterations_used: result.iterations_used,
            transcript_ref,
            model_used: model_config.model_id,
            token_input: result.token_input,
            token_output: result.token_output,
            latency_ms: elapsed_ms.max(0) as u64,
            messages: transcript_after_last_user(&subagent.full_messages()),
        })
    }
}

fn transcript_after_last_user(messages: &[crate::types::Message]) -> Vec<crate::types::Message> {
    let start = messages
        .iter()
        .rposition(|message| message.role == crate::types::Role::User)
        .map(|index| index + 1)
        .unwrap_or(0);
    messages[start..]
        .iter()
        .filter(|message| message.role != crate::types::Role::System)
        .cloned()
        .map(embed_reasoning_in_content)
        .collect()
}

fn embed_reasoning_in_content(mut message: crate::types::Message) -> crate::types::Message {
    if message.role != crate::types::Role::Assistant {
        return message;
    }
    let Some(text) = message
        .reasoning
        .as_ref()
        .and_then(|reasoning| reasoning.text.clone())
        .filter(|text| !text.is_empty())
    else {
        return message;
    };
    let content = message.content.clone().unwrap_or_default();
    if content.contains("<think>") {
        return message;
    }
    message.content = Some(if content.is_empty() {
        format!("<think>{text}</think>")
    } else {
        format!("<think>{text}</think>\n{content}")
    });
    message
}

fn require_swarm_working_dir(working_dir: Option<&str>) -> Result<String> {
    let cwd = working_dir.map(str::trim).unwrap_or_default();
    if cwd.is_empty() {
        anyhow::bail!("swarm turns require a bound execution workspace");
    }
    let path = std::path::Path::new(cwd);
    if !path.is_absolute() {
        anyhow::bail!("swarm execution workspace must be an absolute path");
    }
    Ok(cwd.to_string())
}

// Helper kept only for legacy tests or archival tools if needed later.
#[allow(dead_code)]
fn build_agent_memory_store(brain: &Brain, storage: Storage) -> AgentMemoryStore {
    if let Some(model) = brain.embedding_model() {
        return AgentMemoryStore::new(storage, model);
    }
    AgentMemoryStore::without_embedding(storage)
}
