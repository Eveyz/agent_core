//! Tauri IPC commands and runtime adapters for Custom Agents, Multi-Agent Channels,
//! RoomBoards, Workspace Modes, and Swarm interventions.

use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::agent_conversation_runtime;
use crate::{AppState, FrontendSession, to_frontend_session};

#[derive(serde::Serialize)]
pub struct AgentConversationView {
    pub conversation: agent_core::AgentConversation,
    pub session: FrontendSession,
    pub messaging: agent_core::MessageObservation,
    pub channel: Option<agent_core::Channel>,
    pub entries: Vec<agent_core::ChannelEntry>,
    pub wait_reason: Option<String>,
    pub approvals: Vec<agent_conversation_runtime::AgentConversationApprovalUpdate>,
    pub pending_messages: Vec<agent_conversation_runtime::AgentConversationPendingMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_run: Option<agent_core::RunView>,
    #[serde(default)]
    pub queued_runs: Vec<agent_core::QueuedRunView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_board: Option<agent_core::RoomBoard>,
}

#[derive(serde::Serialize)]
pub struct AgentConversationSendResult {
    pub view: AgentConversationView,
    pub deliveries: Vec<agent_core::DeliveryReceipt>,
}

fn user_facing_channel_error(error: impl std::fmt::Display) -> String {
    agent_core::user_facing_run_error(error)
}

fn nonempty_idempotency_key(key: Option<String>) -> String {
    match key {
        Some(key) if !key.trim().is_empty() => key,
        _ => uuid::Uuid::new_v4().to_string(),
    }
}

fn conversation_wait_reason(
    approvals: &[agent_conversation_runtime::AgentConversationApprovalUpdate],
    pending_messages: &[agent_conversation_runtime::AgentConversationPendingMessage],
    active_run: Option<&agent_core::ChannelRun>,
    queued_depth: usize,
) -> Option<String> {
    if !approvals.is_empty() {
        return Some("waiting_approval".into());
    }
    if let Some(run) = active_run {
        match run.status {
            agent_core::ChannelRunStatus::WaitingWorkspace => {
                return Some("waiting_workspace".into());
            }
            agent_core::ChannelRunStatus::WaitingApproval => {
                return Some("waiting_approval".into());
            }
            agent_core::ChannelRunStatus::Queued => {
                return Some("queued_behind_run".into());
            }
            agent_core::ChannelRunStatus::WaitingInput => {
                return Some("waiting_input".into());
            }
            agent_core::ChannelRunStatus::WaitingAgent
            | agent_core::ChannelRunStatus::Running
            | agent_core::ChannelRunStatus::Completing
            | agent_core::ChannelRunStatus::Cancelling => {
                return Some("waiting_agent".into());
            }
            agent_core::ChannelRunStatus::Failed | agent_core::ChannelRunStatus::Interrupted => {
                return Some("run_failed".into());
            }
            _ => {}
        }
    }
    if queued_depth > 0 {
        return Some("queued_behind_run".into());
    }
    if !pending_messages.is_empty() {
        return Some("waiting_agent".into());
    }
    None
}

// ── Custom Agent CRUD & Memory ──────────────────────────────────────

/// Build an [`AgentMemoryStore`] from the Brain's embedding configuration.
fn build_agent_memory_store(
    brain: &agent_core::Brain,
    storage: agent_core::memory::storage::Storage,
) -> agent_core::agent_registry::AgentMemoryStore {
    if let Some(ref mem) = brain.config().memory {
        if mem.embedding_enabled {
            if let Ok(model) =
                agent_core::memory::embedding::EmbeddingModel::new(&mem.embedding_model)
            {
                return agent_core::agent_registry::AgentMemoryStore::new(
                    storage,
                    Arc::new(model),
                );
            }
        }
    }
    agent_core::agent_registry::AgentMemoryStore::without_embedding(storage)
}

/// List the names of all available tools (for the agent editor's tool picker).
#[tauri::command]
pub async fn list_available_tools(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    let run_manager = state.run_manager.lock().await;
    let brain = run_manager.brain().clone();
    drop(run_manager);
    let registry = brain.build_tool_registry(agent_core::AgentMode::Build);
    Ok(registry
        .list_names()
        .iter()
        .map(|s| s.to_string())
        .collect())
}

#[tauri::command]
pub async fn create_agent(
    state: State<'_, AppState>,
    name: String,
    description: Option<String>,
    system_prompt: Option<String>,
    model: Option<String>,
    skills: Option<Vec<String>>,
    tools: Option<Vec<String>>,
    permission_mode: Option<String>,
    max_iterations: Option<usize>,
    max_context_tokens: Option<usize>,
    memory_enabled: Option<u8>,
    memory_group: Option<String>,
    icon: Option<String>,
    color: Option<String>,
) -> Result<agent_core::agent_registry::AgentDef, String> {
    let registry = state.agent_registry.clone();
    let now = chrono::Utc::now().to_rfc3339();
    let def = agent_core::agent_registry::AgentDef {
        id: String::new(),
        name,
        description: description.unwrap_or_default(),
        system_prompt: system_prompt.unwrap_or_default(),
        model: model.unwrap_or_default(),
        skills: skills.unwrap_or_default(),
        tools: tools.unwrap_or_default(),
        permission_mode: permission_mode.unwrap_or_else(|| "standard".to_string()),
        permission_rules: serde_json::Value::Array(Vec::new()),
        max_iterations: max_iterations.unwrap_or(50),
        max_context_tokens: max_context_tokens.unwrap_or(32000),
        memory_enabled: memory_enabled.unwrap_or(1),
        memory_group: memory_group.unwrap_or_default(),
        icon: icon.unwrap_or_default(),
        color: color.unwrap_or_default(),
        created_at: now.clone(),
        updated_at: now,
    };
    let storage = registry.storage().clone();
    tokio::task::spawn_blocking(move || {
        agent_core::agent_registry::create(&storage, &def).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("create_agent task failed: {e}"))?
}

#[tauri::command]
pub async fn list_agents(
    state: State<'_, AppState>,
) -> Result<Vec<agent_core::agent_registry::AgentDef>, String> {
    let storage = state.storage.clone();
    tokio::task::spawn_blocking(move || {
        agent_core::agent_registry::list(&storage).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("list_agents task failed: {e}"))?
}

#[tauri::command]
pub async fn get_agent(
    state: State<'_, AppState>,
    id: String,
) -> Result<agent_core::agent_registry::AgentDef, String> {
    let storage = state.storage.clone();
    tokio::task::spawn_blocking(move || {
        agent_core::agent_registry::get(&storage, &id).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("get_agent task failed: {e}"))?
}

#[tauri::command]
pub async fn update_agent(
    state: State<'_, AppState>,
    id: String,
    name: Option<String>,
    description: Option<String>,
    system_prompt: Option<String>,
    model: Option<String>,
    skills: Option<Vec<String>>,
    tools: Option<Vec<String>>,
    permission_mode: Option<String>,
    permission_rules: Option<serde_json::Value>,
    max_iterations: Option<usize>,
    max_context_tokens: Option<usize>,
    memory_enabled: Option<u8>,
    memory_group: Option<String>,
    icon: Option<String>,
    color: Option<String>,
) -> Result<agent_core::agent_registry::AgentDef, String> {
    let storage = state.storage.clone();
    let updates = agent_core::agent_registry::AgentDefUpdate {
        name,
        description,
        system_prompt,
        model,
        skills,
        tools,
        permission_mode,
        permission_rules,
        max_iterations,
        max_context_tokens,
        memory_enabled,
        memory_group,
        icon,
        color,
    };
    tokio::task::spawn_blocking(move || {
        agent_core::agent_registry::update(&storage, &id, &updates).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("update_agent task failed: {e}"))?
}

#[tauri::command]
pub async fn delete_agent(state: State<'_, AppState>, id: String) -> Result<(), String> {
    let storage = state.storage.clone();
    tokio::task::spawn_blocking(move || {
        agent_core::agent_registry::delete(&storage, &id).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("delete_agent task failed: {e}"))?
}

#[tauri::command]
pub async fn get_agent_persona_memory(
    agent_id: String,
) -> Result<agent_core::agent_registry::AgentPersonaMemoryView, String> {
    tokio::task::spawn_blocking(move || build_persona_memory_view(&agent_id))
        .await
        .map_err(|e| format!("get_agent_persona_memory task failed: {e}"))?
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn save_agent_persona_memory(
    agent_id: String,
    content: String,
) -> Result<agent_core::agent_registry::AgentPersonaMemoryView, String> {
    tokio::task::spawn_blocking(move || {
        let path = agent_core::paths::agent_memory_md_path(&agent_id);
        agent_core::agent_registry::write_agent_memory_at(&path, &content)?;
        build_persona_memory_view(&agent_id)
    })
    .await
    .map_err(|e| format!("save_agent_persona_memory task failed: {e}"))?
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn restore_agent_persona_memory_backup(
    agent_id: String,
) -> Result<agent_core::agent_registry::AgentPersonaMemoryView, String> {
    tokio::task::spawn_blocking(move || {
        let path = agent_core::paths::agent_memory_md_path(&agent_id);
        agent_core::agent_registry::restore_agent_memory_backup_at(&path)?;
        build_persona_memory_view(&agent_id)
    })
    .await
    .map_err(|e| format!("restore_agent_persona_memory_backup task failed: {e}"))?
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn reorganize_agent_persona_memory(
    state: State<'_, AppState>,
    agent_id: String,
) -> Result<serde_json::Value, String> {
    let storage = state.storage.clone();
    let aid_for_def = agent_id.clone();
    let def = tokio::task::spawn_blocking(move || {
        agent_core::agent_registry::get(&storage, &aid_for_def)
    })
    .await
    .map_err(|e| format!("load agent failed: {e}"))?
    .map_err(|e| e.to_string())?;

    let model = {
        let rm = state.run_manager.lock().await;
        let config = rm.brain().config();
        let trimmed = def.model.trim();
        if !trimmed.is_empty() {
            config
                .get_model(trimmed)
                .cloned()
                .or_else(|| config.default_model().ok().cloned())
        } else {
            config.default_model().ok().cloned()
        }
        .ok_or_else(|| "No model configured to reorganize agent memory.".to_string())?
    };

    let mut client = agent_core::client::OpenAIClient::new(model);
    client.set_temperature(0.2);
    let path = agent_core::paths::agent_memory_md_path(&agent_id);
    let (_, before_chars, after_chars) = agent_core::agent_registry::reorganize_agent_memory_at(
        &path, &def.name, &client,
    )
    .await
    .map_err(|e| e.to_string())?;

    let view = tokio::task::spawn_blocking(move || build_persona_memory_view(&agent_id))
        .await
        .map_err(|e| format!("reload persona memory failed: {e}"))?
        .map_err(|e| e.to_string())?;

    Ok(serde_json::json!({
        "view": view,
        "before_chars": before_chars,
        "after_chars": after_chars,
    }))
}

#[tauri::command]
pub async fn delete_agent_memory_entry(
    state: State<'_, AppState>,
    entry_id: String,
) -> Result<bool, String> {
    let storage = state.storage.clone();
    tokio::task::spawn_blocking(move || {
        let store = agent_core::agent_registry::AgentMemoryStore::without_embedding(storage);
        store.delete(&entry_id)
    })
    .await
    .map_err(|e| format!("delete_agent_memory_entry task failed: {e}"))?
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn clear_agent_legacy_memories(
    state: State<'_, AppState>,
    agent_id: String,
) -> Result<usize, String> {
    let storage = state.storage.clone();
    tokio::task::spawn_blocking(move || {
        let def = agent_core::agent_registry::get(&storage, &agent_id)?;
        let store = agent_core::agent_registry::AgentMemoryStore::without_embedding(storage);
        store.clear_for_key(def.memory_key())
    })
    .await
    .map_err(|e| format!("clear_agent_legacy_memories task failed: {e}"))?
    .map_err(|e| e.to_string())
}

fn build_persona_memory_view(
    agent_id: &str,
) -> anyhow::Result<agent_core::agent_registry::AgentPersonaMemoryView> {
    let path = agent_core::paths::agent_memory_md_path(agent_id);
    let content = agent_core::agent_registry::read_agent_memory_at(&path)?;
    let has_backup = agent_core::agent_registry::backup_path_for(&path).exists();
    let global_raw =
        std::fs::read_to_string(agent_core::paths::get_global_agverse_md_path()).unwrap_or_default();
    let global_preview = agent_core::memory::agverse_md::prepare_for_injection(
        &global_raw,
        &agent_core::memory::agverse_md::InjectOptions {
            budget_chars: agent_core::agent_registry::SHARED_GLOBAL_PROFILE_BUDGET_CHARS,
            pending_inject_max: 0,
        },
    );
    Ok(agent_core::agent_registry::AgentPersonaMemoryView {
        agent_id: agent_id.to_string(),
        path: path.display().to_string(),
        char_count: content.chars().count(),
        budget_chars: agent_core::agent_registry::AGENT_MEMORY_BUDGET_CHARS,
        content,
        has_backup,
        global_profile_chars: global_preview.chars().count(),
        global_profile_preview: global_preview,
    })
}

#[tauri::command]
pub async fn search_agent_memory(
    state: State<'_, AppState>,
    agent_id: String,
    query: String,
    top_k: Option<usize>,
) -> Result<Vec<serde_json::Value>, String> {
    let run_manager = state.run_manager.lock().await;
    let brain = run_manager.brain().clone();
    drop(run_manager);
    let storage = state.storage.clone();
    let def = {
        let storage = storage.clone();
        tokio::task::spawn_blocking(move || {
            agent_core::agent_registry::get(&storage, &agent_id).map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| format!("task failed: {e}"))??
    };
    let memory_key = def.memory_key().to_string();
    let store = build_agent_memory_store(&brain, storage);
    let top_k = top_k.unwrap_or(5);
    tokio::task::spawn_blocking(move || {
        let records = store
            .search(&memory_key, &query, top_k)
            .map_err(|e| e.to_string())?;
        Ok(records
            .into_iter()
            .map(|r| {
                serde_json::json!({
                    "id": r.id,
                    "role": r.role,
                    "content": r.content,
                    "importance": r.importance,
                    "category": format!("{:?}", r.category),
                    "created_at": r.created_at,
                })
            })
            .collect::<Vec<_>>())
    })
    .await
    .map_err(|e| format!("search_agent_memory task failed: {e}"))?
}

#[tauri::command]
pub async fn get_agent_history(
    state: State<'_, AppState>,
    agent_id: String,
    limit: Option<usize>,
) -> Result<Vec<agent_core::agent_registry::AgentHistoryEntry>, String> {
    let storage = state.storage.clone();
    let limit = limit.unwrap_or(50);
    tokio::task::spawn_blocking(move || {
        agent_core::agent_registry::history::list(&storage, &agent_id, limit)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("get_agent_history task failed: {e}"))?
}

// ── Agent Conversations & Channels ──────────────────────────────────

async fn load_agent_conversation_view(
    room: agent_core::ChannelRoom,
    messaging: agent_core::AgentMessaging,
    agent_conversation_runtime: agent_conversation_runtime::AgentConversationRuntime,
    session_manager: Arc<agent_core::SessionManager>,
    conversation: agent_core::AgentConversation,
) -> Result<AgentConversationView, String> {
    let conversation_id = conversation.id.clone();
    let session_id = conversation.session_id.clone();
    tokio::task::spawn_blocking(move || {
        let snapshot = room
            .snapshot(&conversation.id)
            .map_err(|error| error.to_string())?;
        let messaging = messaging
            .observe(&conversation_id, 0)
            .map_err(|error| error.to_string())?;
        let approvals = agent_conversation_runtime.pending_for_conversation(&conversation_id);
        let pending_messages =
            agent_conversation_runtime.pending_messages_for_conversation(&conversation_id);
        let wait_reason = conversation_wait_reason(
            &approvals,
            &pending_messages,
            snapshot.active_run.as_ref().map(|view| &view.run),
            snapshot.queued_runs.len(),
        );
        let room_board = room.store().load_room_board(&conversation.id).ok();
        let session = session_manager
            .resume(&session_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("agent conversation session '{session_id}' not found"))?;
        Ok(AgentConversationView {
            conversation,
            session: to_frontend_session(session),
            messaging,
            channel: Some(snapshot.channel),
            entries: snapshot.entries,
            wait_reason,
            approvals,
            pending_messages,
            active_run: snapshot.active_run,
            queued_runs: snapshot.queued_runs,
            room_board,
        })
    })
    .await
    .map_err(|error| format!("load agent conversation task failed: {error}"))?
}

struct AgentConversationTurn {
    result: Result<agent_core::agent_registry::CustomAgentRunResult, String>,
    workspace_lease: Option<agent_core::TurnWorkspaceLease>,
    agent_lease: Option<agent_core::ActiveAgentRunLease>,
    swarm_id: Option<String>,
}

fn bind_channel_swarm(
    coordinator: &agent_core::SwarmCoordinator,
    source: &agent_core::AgentConversation,
    instruction: &str,
    preferred_run_id: Option<&str>,
) -> Result<agent_core::SwarmRun, String> {
    if let Some(run_id) = preferred_run_id {
        let snapshot = coordinator
            .snapshot(run_id)
            .map_err(|error| error.to_string())?;
        match snapshot.run.status {
            agent_core::SwarmStatus::Running => return Ok(snapshot.run),
            _ => {}
        }
    }
    coordinator
        .start_or_continue(
            &source.id,
            &source.project_id,
            &source.agent_id,
            instruction,
        )
        .map_err(user_facing_channel_error)
}

async fn run_agent_conversation_turn(
    state: &State<'_, AppState>,
    app_handle: &AppHandle,
    conversation: &agent_core::AgentConversation,
    input: String,
    input_metadata: Option<serde_json::Value>,
    trigger: &str,
    swarm_run_id: Option<String>,
    swarm_turn_id: Option<String>,
    orchestration_context: Option<String>,
    expose_swarm_tools: bool,
    pending_user_input: Option<String>,
    cancel_token: agent_core::CancellationToken,
) -> AgentConversationTurn {
    let empty = |error: String| AgentConversationTurn {
        result: Err(error),
        workspace_lease: None,
        agent_lease: None,
        swarm_id: None,
    };
    let brain = {
        let run_manager = state.run_manager.lock().await;
        run_manager.brain().clone()
    };
    let storage = state.storage.clone();
    let agent_id = conversation.agent_id.clone();
    let agent = tokio::task::spawn_blocking({
        let storage = storage.clone();
        move || agent_core::agent_registry::get(&storage, &agent_id)
    })
    .await
    .map_err(|error| format!("load custom agent task failed: {error}"))
    .and_then(|result| result.map_err(|error| error.to_string()));
    let agent = match agent {
        Ok(agent) => agent,
        Err(error) => return empty(error),
    };
    let permission_config =
        agent_core::agent_registry::build_permission_config(&agent, &brain.config().permissions);
    let runner = agent_core::agent_registry::CustomAgentRunner::new(
        storage,
        brain,
        state.session_manager.clone(),
    );
    let active_turn_id = swarm_turn_id.unwrap_or_else(|| format!("user:{}", uuid::Uuid::new_v4()));
    let approval_turn = state.agent_conversation_runtime.begin_forwarding_turn(
        app_handle.clone(),
        active_turn_id.clone(),
        conversation.id.clone(),
        conversation.agent_id.clone(),
        pending_user_input,
    );
    let agent_lease = state
        .active_agent_runs
        .enter(
            conversation.agent_id.clone(),
            active_turn_id.clone(),
            agent_core::AgentRunLane::User,
            cancel_token.clone(),
        )
        .await;
    let swarm = match bind_channel_swarm(
        &state.swarm_coordinator,
        conversation,
        &input,
        swarm_run_id.as_deref(),
    ) {
        Ok(swarm) => swarm,
        Err(error) => {
            return AgentConversationTurn {
                result: Err(error),
                workspace_lease: None,
                agent_lease: Some(agent_lease),
                swarm_id: None,
            };
        }
    };
    let mut workspace_lease = None;
    let mut working_dir = None;
    match state
        .swarm_coordinator
        .begin_turn(
            &swarm.id,
            &conversation.agent_id,
            &active_turn_id,
            agent_core::AgentRunLane::User,
            &cancel_token,
        )
        .await
    {
        Ok(lease) => {
            if let Ok(Some(run)) = state.channel_room.store().active_run(&conversation.id) {
                if run.status == agent_core::ChannelRunStatus::WaitingWorkspace {
                    let _ = state.channel_room.store().set_run_status(
                        &run.id,
                        agent_core::ChannelRunStatus::Running,
                        "",
                    );
                    let _ = app_handle.emit(
                        "channel-list-updated",
                        serde_json::json!({ "channel_id": &conversation.id }),
                    );
                }
            }
            if let Some(lease) = lease {
                working_dir = Some(lease.execution_scope().cwd.clone());
                workspace_lease = Some(lease);
            }
        }
        Err(error) => {
            let wait = user_facing_channel_error(&error);
            if wait == "Waiting for workspace" {
                if let Ok(Some(run)) = state.channel_room.store().active_run(&conversation.id) {
                    let _ = state.channel_room.store().set_run_status(
                        &run.id,
                        agent_core::ChannelRunStatus::WaitingWorkspace,
                        "",
                    );
                    let _ = app_handle.emit(
                        "channel-list-updated",
                        serde_json::json!({ "channel_id": &conversation.id }),
                    );
                }
            }
            return AgentConversationTurn {
                result: Err(wait),
                workspace_lease: None,
                agent_lease: Some(agent_lease),
                swarm_id: Some(swarm.id),
            };
        }
    }
    let swarm_context = (if expose_swarm_tools {
        Some(swarm.id.clone())
    } else {
        None
    })
    .and_then(|run_id| {
        state
            .swarm_coordinator
            .snapshot(&run_id)
            .ok()
            .map(|snapshot| agent_core::SwarmToolContext {
                run_id: run_id.clone(),
                agent_id: conversation.agent_id.clone(),
                next_hop: 1,
                effect_scope_id: format!(
                    "user-turn:{}:{}",
                    conversation.agent_id, snapshot.run.turns_used
                ),
                active_task_id: None,
                active_turn_id: Some(active_turn_id.clone()),
                coordinator: state.swarm_coordinator.clone(),
            })
    });
    let projected = state
        .channel_room
        .store()
        .active_run(&conversation.id)
        .ok()
        .flatten()
        .and_then(|run| {
            state
                .channel_room
                .project_run(&run.id, &conversation.agent_id)
                .ok()
        });
    let context_mode = if projected.is_some() {
        agent_core::agent_registry::CustomAgentContextMode::Projected
    } else {
        agent_core::agent_registry::CustomAgentContextMode::ResumeSession
    };
    let result = runner
        .run(agent_core::agent_registry::CustomAgentInvocation {
            agent,
            input,
            session_id: conversation.session_id.clone(),
            working_dir,
            workflow_run_id: None,
            trigger: trigger.to_string(),
            permission_config,
            approval_resolver: Some(approval_turn.resolver()),
            cancel_token,
            event_tx: Some(approval_turn.event_sender()),
            subagent_depth: 0,
            context_mode,
            input_metadata,
            record_history: true,
            orchestration_context,
            swarm_context,
            channel_tool_context: None,
            projected_messages: projected.as_ref().map(|input| input.history.clone()),
            projected_system_context: projected
                .as_ref()
                .map(|input| input.trusted_system_context.clone()),
            projected_trailing_context: projected
                .map(|input| input.trailing_turn_context)
                .filter(|s| !s.trim().is_empty()),
        })
        .await;
    drop(approval_turn);
    AgentConversationTurn {
        result: result.map_err(|error| error.to_string()),
        workspace_lease,
        agent_lease: Some(agent_lease),
        swarm_id: Some(swarm.id),
    }
}

pub(crate) async fn append_agent_conversation_user_message(
    session_manager: Arc<agent_core::SessionManager>,
    conversation: &agent_core::AgentConversation,
    text: String,
    metadata: serde_json::Value,
) -> Result<(), String> {
    let session_id = conversation.session_id.clone();
    tokio::task::spawn_blocking(move || {
        let session = session_manager
            .resume(&session_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("agent conversation session '{session_id}' not found"))?;
        let mut messages = session.messages;
        let mut message = agent_core::Message::user(&text);
        message.metadata = Some(metadata);
        messages.push(message);
        session_manager
            .save(
                Some(&session_id),
                &messages,
                &session.meta.cwd,
                &session.meta.model_used,
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    })
    .await
    .map_err(|error| format!("append agent conversation task failed: {error}"))?
}

#[tauri::command]
pub async fn open_agent_conversation(
    app: AppHandle,
    state: State<'_, AppState>,
    agent_id: String,
    project_id: Option<String>,
) -> Result<AgentConversationView, String> {
    let room = state.channel_room.clone();
    let project = project_id
        .clone()
        .unwrap_or_else(|| "__adhoc_chat__".into());
    let channel_id = tokio::task::spawn_blocking({
        let room = room.clone();
        let agent_id = agent_id.clone();
        move || match room.command(agent_core::ChannelCommand::EnsureDirect {
            agent_id,
            project_id: project,
            idempotency_key: uuid::Uuid::new_v4().to_string(),
        })? {
            agent_core::CommandOutcome::DirectOpened { channel_id, .. } => Ok(channel_id),
            other => anyhow::bail!("unexpected ensure-direct outcome: {other:?}"),
        }
    })
    .await
    .map_err(|error| format!("open agent conversation task failed: {error}"))?
    .map_err(|error: anyhow::Error| error.to_string())?;
    let _ = app.emit(
        "channel-list-updated",
        serde_json::json!({ "channel_id": channel_id }),
    );
    let messaging = state.agent_messaging.clone();
    let conversation = tokio::task::spawn_blocking({
        let messaging = messaging.clone();
        move || messaging.conversation(&channel_id)
    })
    .await
    .map_err(|error| format!("open agent conversation task failed: {error}"))?
    .map_err(|error| error.to_string())?;
    load_agent_conversation_view(
        room,
        messaging,
        state.agent_conversation_runtime.clone(),
        state.session_manager.clone(),
        conversation,
    )
    .await
}

#[tauri::command]
pub async fn list_agent_conversations(
    state: State<'_, AppState>,
    project_id: Option<String>,
) -> Result<Vec<agent_core::AgentConversation>, String> {
    let messaging = state.agent_messaging.clone();
    tokio::task::spawn_blocking(move || {
        messaging.list_conversations(project_id.as_deref().unwrap_or("__adhoc_chat__"))
    })
    .await
    .map_err(|error| format!("list agent conversations task failed: {error}"))?
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn create_agent_channel(
    app: AppHandle,
    state: State<'_, AppState>,
    title: String,
    agent_ids: Vec<String>,
    lead_agent_id: Option<String>,
    project_id: Option<String>,
    idempotency_key: Option<String>,
) -> Result<agent_core::Channel, String> {
    let room = state.channel_room.clone();
    let channel = tokio::task::spawn_blocking(move || {
        let outcome = room.command(agent_core::ChannelCommand::CreateChannel {
            title,
            agent_ids,
            lead_agent_id: lead_agent_id.unwrap_or_default(),
            project_id: Some(project_id.unwrap_or_else(|| "__adhoc_chat__".into())),
            idempotency_key: nonempty_idempotency_key(idempotency_key),
        })?;
        match outcome {
            agent_core::CommandOutcome::ChannelCreated { channel_id } => room.channel(&channel_id),
            other => anyhow::bail!("unexpected create outcome: {other:?}"),
        }
    })
    .await
    .map_err(|error| format!("create channel task failed: {error}"))?
    .map_err(|error| error.to_string())?;
    let _ = app.emit(
        "channel-list-updated",
        serde_json::json!({ "channel_id": channel.id }),
    );
    Ok(channel)
}

#[tauri::command]
pub async fn create_direct_channel(
    app: AppHandle,
    state: State<'_, AppState>,
    agent_id: String,
    project_id: Option<String>,
) -> Result<agent_core::Channel, String> {
    let room = state.channel_room.clone();
    let channel = tokio::task::spawn_blocking(move || {
        let outcome = room.command(agent_core::ChannelCommand::EnsureDirect {
            agent_id,
            project_id: project_id.unwrap_or_else(|| "__adhoc_chat__".into()),
            idempotency_key: uuid::Uuid::new_v4().to_string(),
        })?;
        match outcome {
            agent_core::CommandOutcome::DirectOpened { channel_id, .. } => {
                room.channel(&channel_id)
            }
            other => anyhow::bail!("unexpected direct outcome: {other:?}"),
        }
    })
    .await
    .map_err(|error| format!("create direct channel task failed: {error}"))?
    .map_err(|error| error.to_string())?;
    let _ = app.emit(
        "channel-list-updated",
        serde_json::json!({ "channel_id": channel.id }),
    );
    Ok(channel)
}

#[tauri::command]
pub async fn list_channels(
    state: State<'_, AppState>,
    project_id: Option<String>,
) -> Result<agent_core::ChannelListPage, String> {
    let room = state.channel_room.clone();
    tokio::task::spawn_blocking(move || {
        room.list(agent_core::ListScope {
            project_id: project_id.unwrap_or_else(|| "__adhoc_chat__".into()),
            after_updated_at: None,
            limit: None,
        })
    })
    .await
    .map_err(|error| format!("list channels task failed: {error}"))?
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn add_channel_member(
    app: AppHandle,
    state: State<'_, AppState>,
    channel_id: String,
    agent_id: String,
) -> Result<agent_core::Channel, String> {
    let room = state.channel_room.clone();
    let emit_channel_id = channel_id.clone();
    let channel = tokio::task::spawn_blocking(move || {
        room.command(agent_core::ChannelCommand::AddMember {
            channel_id: channel_id.clone(),
            agent_id,
        })?;
        room.channel(&channel_id)
    })
    .await
    .map_err(|error| format!("add channel member task failed: {error}"))?
    .map_err(|error| error.to_string())?;
    let _ = app.emit(
        "channel-list-updated",
        serde_json::json!({ "channel_id": emit_channel_id }),
    );
    Ok(channel)
}

#[tauri::command]
pub async fn remove_channel_member(
    app: AppHandle,
    state: State<'_, AppState>,
    channel_id: String,
    agent_id: String,
) -> Result<agent_core::Channel, String> {
    let room = state.channel_room.clone();
    let emit_channel_id = channel_id.clone();
    let channel = tokio::task::spawn_blocking(move || {
        room.command(agent_core::ChannelCommand::RemoveMember {
            channel_id: channel_id.clone(),
            agent_id,
        })?;
        room.channel(&channel_id)
    })
    .await
    .map_err(|error| format!("remove channel member task failed: {error}"))?
    .map_err(|error| error.to_string())?;
    let _ = app.emit(
        "channel-list-updated",
        serde_json::json!({ "channel_id": emit_channel_id }),
    );
    Ok(channel)
}

#[tauri::command]
pub async fn set_channel_lead(
    app: AppHandle,
    state: State<'_, AppState>,
    channel_id: String,
    agent_id: String,
) -> Result<agent_core::Channel, String> {
    let room = state.channel_room.clone();
    let emit_channel_id = channel_id.clone();
    let channel = tokio::task::spawn_blocking(move || {
        room.command(agent_core::ChannelCommand::ChangeLead {
            channel_id: channel_id.clone(),
            agent_id,
        })?;
        room.channel(&channel_id)
    })
    .await
    .map_err(|error| format!("set channel lead task failed: {error}"))?
    .map_err(|error| error.to_string())?;
    let _ = app.emit(
        "channel-list-updated",
        serde_json::json!({ "channel_id": emit_channel_id }),
    );
    Ok(channel)
}

#[tauri::command]
pub async fn set_channel_collaboration_mode(
    state: State<'_, AppState>,
    channel_id: String,
    mode: String,
) -> Result<agent_core::Channel, String> {
    let room = state.channel_room.clone();
    tokio::task::spawn_blocking(move || {
        room.store().set_collaboration_mode(&channel_id, &mode)?;
        room.channel(&channel_id)
    })
    .await
    .map_err(|error| format!("set channel collaboration mode task failed: {error}"))?
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn update_agent_channel(
    app: AppHandle,
    state: State<'_, AppState>,
    channel_id: String,
    title: Option<String>,
    instructions: Option<String>,
) -> Result<agent_core::Channel, String> {
    let room = state.channel_room.clone();
    let emit_channel_id = channel_id.clone();
    let channel = tokio::task::spawn_blocking(move || {
        room.command(agent_core::ChannelCommand::UpdateSettings {
            channel_id: channel_id.clone(),
            title,
            instructions,
        })?;
        room.channel(&channel_id)
    })
    .await
    .map_err(|error| format!("update channel task failed: {error}"))?
    .map_err(|error| error.to_string())?;
    let _ = app.emit(
        "channel-list-updated",
        serde_json::json!({ "channel_id": emit_channel_id }),
    );
    Ok(channel)
}

#[tauri::command]
pub async fn list_channel_artifacts(
    state: State<'_, AppState>,
    channel_id: String,
) -> Result<Vec<agent_core::ChannelArtifact>, String> {
    let room = state.channel_room.clone();
    tokio::task::spawn_blocking(move || room.list_artifacts(&channel_id))
        .await
        .map_err(|error| format!("list channel artifacts task failed: {error}"))?
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn delete_channel_artifact(
    state: State<'_, AppState>,
    channel_id: String,
    relative_path: String,
) -> Result<(), String> {
    let room = state.channel_room.clone();
    tokio::task::spawn_blocking(move || room.delete_artifact(&channel_id, &relative_path))
        .await
        .map_err(|error| format!("delete channel artifact task failed: {error}"))?
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn import_channel_paths(
    state: State<'_, AppState>,
    channel_id: String,
    paths: Vec<String>,
) -> Result<Vec<agent_core::ChannelArtifact>, String> {
    let room = state.channel_room.clone();
    tokio::task::spawn_blocking(move || {
        let sources = paths
            .into_iter()
            .map(std::path::PathBuf::from)
            .collect::<Vec<_>>();
        room.import_paths(&channel_id, &sources)
    })
    .await
    .map_err(|error| format!("import channel paths task failed: {error}"))?
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn apply_channel_back(
    state: State<'_, AppState>,
    channel_id: String,
) -> Result<String, String> {
    let room = state.channel_room.clone();
    tokio::task::spawn_blocking(move || room.apply_back(&channel_id))
        .await
        .map_err(|error| format!("apply channel back task failed: {error}"))?
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn mark_channel_read(
    app: AppHandle,
    state: State<'_, AppState>,
    channel_id: String,
    sequence: i64,
) -> Result<agent_core::CommandOutcome, String> {
    let room = state.channel_room.clone();
    let emit_channel_id = channel_id.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        room.command(agent_core::ChannelCommand::MarkRead {
            channel_id,
            sequence,
        })
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())?;
    let _ = app.emit(
        "channel-list-updated",
        serde_json::json!({ "channel_id": emit_channel_id }),
    );
    Ok(outcome)
}

#[tauri::command]
pub async fn retry_channel_turn(
    app: AppHandle,
    state: State<'_, AppState>,
    channel_id: String,
    run_id: String,
    turn_id: String,
) -> Result<agent_core::CommandOutcome, String> {
    let room = state.channel_room.clone();
    let emit_channel_id = channel_id.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        room.command(agent_core::ChannelCommand::RetryTurn {
            channel_id,
            run_id,
            turn_id,
        })
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())?;
    let _ = app.emit(
        "channel-list-updated",
        serde_json::json!({ "channel_id": emit_channel_id }),
    );
    Ok(outcome)
}

#[tauri::command]
pub async fn open_agent_channel(
    state: State<'_, AppState>,
    channel_id: String,
) -> Result<AgentConversationView, String> {
    let messaging = state.agent_messaging.clone();
    let conversation = tokio::task::spawn_blocking({
        let messaging = messaging.clone();
        move || messaging.conversation(&channel_id)
    })
    .await
    .map_err(|error| format!("open channel task failed: {error}"))?
    .map_err(|error| error.to_string())?;
    load_agent_conversation_view(
        state.channel_room.clone(),
        messaging,
        state.agent_conversation_runtime.clone(),
        state.session_manager.clone(),
        conversation,
    )
    .await
}

#[tauri::command]
pub async fn observe_agent_swarm(
    state: State<'_, AppState>,
    run_id: String,
    after_sequence: Option<i64>,
) -> Result<agent_core::SwarmObservation, String> {
    let coordinator = state.swarm_coordinator.clone();
    tokio::task::spawn_blocking(move || coordinator.observe(&run_id, after_sequence.unwrap_or(0)))
        .await
        .map_err(|error| format!("observe agent swarm task failed: {error}"))?
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn command_agent_swarm(
    state: State<'_, AppState>,
    app_handle: AppHandle,
    run_id: String,
    command: agent_core::SwarmCommand,
) -> Result<agent_core::SwarmSnapshot, String> {
    let intervention = match &command {
        agent_core::SwarmCommand::Intervene { instruction, .. } => Some(instruction.clone()),
        _ => None,
    };
    let coordinator = state.swarm_coordinator.clone();
    let snapshot = tokio::task::spawn_blocking(move || coordinator.command(&run_id, command))
        .await
        .map_err(|error| format!("command agent swarm task failed: {error}"))?
        .map_err(|error| error.to_string())?;
    let Some(instruction) = intervention else {
        return Ok(snapshot);
    };
    let conversation = state
        .agent_messaging
        .open_conversation(&snapshot.run.root_agent_id, Some(&snapshot.run.project_id))
        .map_err(|error| error.to_string())?;
    let turn_id = format!("user:{}", uuid::Uuid::new_v4());
    let turn = run_agent_conversation_turn(
        &state,
        &app_handle,
        &conversation,
        instruction,
        None,
        "swarm_intervention",
        Some(snapshot.run.id.clone()),
        Some(turn_id.clone()),
        None,
        true,
        None,
        agent_core::CancellationToken::new(),
    )
    .await;
    let AgentConversationTurn {
        result,
        workspace_lease,
        agent_lease,
        swarm_id,
    } = turn;
    let swarm_id = swarm_id.unwrap_or_else(|| snapshot.run.id.clone());
    let outcome = (|| -> Result<(), String> {
        match result {
            Ok(result) => {
                let current = state
                    .swarm_coordinator
                    .snapshot(&swarm_id)
                    .map_err(|error| error.to_string())?;
                if current.run.status == agent_core::SwarmStatus::Running
                    && current.run.root_agent_id == conversation.agent_id
                    && current.run.messages_used == snapshot.run.messages_used
                {
                    let _ = state.swarm_coordinator.command(
                        &current.run.id,
                        agent_core::SwarmCommand::Complete {
                            agent_id: conversation.agent_id,
                            summary: result.output,
                            current_task_id: None,
                            current_turn_id: Some(turn_id.clone()),
                        },
                    );
                }
                Ok(())
            }
            Err(error) => {
                state
                    .swarm_coordinator
                    .mark_needs_attention(&swarm_id, &error)
                    .map_err(|mark_error| mark_error.to_string())?;
                Err(error)
            }
        }
    })();
    let finish = match workspace_lease {
        Some(lease) => state
            .swarm_coordinator
            .finish_turn(lease)
            .map_err(|error| error.to_string()),
        None => Ok(()),
    };
    drop(agent_lease);
    outcome?;
    finish?;
    state
        .swarm_coordinator
        .snapshot(&swarm_id)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn get_channel_room_board(
    state: State<'_, AppState>,
    channel_id: String,
) -> Result<agent_core::RoomBoard, String> {
    let room = state.channel_room.clone();
    tokio::task::spawn_blocking(move || room.store().load_room_board(&channel_id))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn get_channel_workspace_mode(
    state: State<'_, AppState>,
    channel_id: String,
) -> Result<String, String> {
    let room = state.channel_room.clone();
    tokio::task::spawn_blocking(move || {
        room.store()
            .workspace_mode(&channel_id)
            .map(|mode| mode.as_str().to_string())
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn set_channel_workspace_mode(
    state: State<'_, AppState>,
    channel_id: String,
    mode: String,
) -> Result<String, String> {
    let room = state.channel_room.clone();
    let parsed = agent_core::ChannelWorkspaceMode::parse(&mode);
    tokio::task::spawn_blocking(move || {
        room.store().set_workspace_mode(&channel_id, parsed)?;
        Ok::<_, anyhow::Error>(parsed.as_str().to_string())
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())
}

struct TauriChannelEventSink {
    app: AppHandle,
}

impl agent_core::ChannelEventSink for TauriChannelEventSink {
    fn begin_turn(
        &self,
        channel_id: &str,
        agent_id: &str,
        turn_id: &str,
        pending_user_input: Option<String>,
    ) -> agent_core::channel::TurnEventRegistration {
        let state = self.app.state::<AppState>();
        let forwarding = state.agent_conversation_runtime.begin_forwarding_turn(
            self.app.clone(),
            turn_id.to_string(),
            channel_id.to_string(),
            agent_id.to_string(),
            pending_user_input,
        );
        let event_tx = Some(forwarding.event_sender());
        let approval_resolver = Some(forwarding.resolver());
        agent_core::channel::TurnEventRegistration {
            event_tx,
            approval_resolver,
            _guard: Some(Box::new(forwarding)),
        }
    }

    fn on_run_updated(&self, channel_id: &str, run_id: &str) {
        let payload = serde_json::json!([{
            "conversation_id": channel_id,
            "channel_id": channel_id,
            "run_id": run_id,
            "run_updated": true,
        }]);
        let _ = self.app.emit("agent-conversation-event-batch", &payload);
        let _ = self.app.emit(
            "channel-list-updated",
            serde_json::json!({ "channel_id": channel_id }),
        );
    }
}

pub(crate) struct AppDriveExecutor {
    pub(crate) app: AppHandle,
}

impl agent_core::RoomExecutor for AppDriveExecutor {
    fn schedule(&self, room: agent_core::ChannelRoom, run_id: String) {
        let app = self.app.clone();
        tauri::async_runtime::spawn(async move {
            let state = app.state::<AppState>();
            let brain_snapshot = state.brain_snapshot.clone();
            let driver = agent_core::ChannelDriver::new(
                state.storage.clone(),
                Arc::new(move || brain_snapshot.read().clone()),
                state.session_manager.clone(),
                state.active_agent_runs.clone(),
                state.channel_workspace_leases.clone(),
                Arc::new(TauriChannelEventSink { app: app.clone() }),
            );
            let run_id_for_err = run_id.clone();
            if let Err(error) = driver.drive_run(room.clone(), run_id).await {
                eprintln!("[channel] run failed: {error:#}");
                let channel_id = room
                    .store()
                    .run(&run_id_for_err)
                    .ok()
                    .map(|r| r.channel_id);
                let _ = app.emit(
                    "channel-list-updated",
                    serde_json::json!({ "channel_id": channel_id }),
                );
            }
        });
    }
}

#[tauri::command]
pub async fn send_agent_conversation_message(
    app: AppHandle,
    state: State<'_, AppState>,
    conversation_id: String,
    input: String,
    agent_mentions: Option<Vec<agent_core::workflow::runtime::AgentMention>>,
    priority: Option<bool>,
    ask_everyone: Option<bool>,
    idempotency_key: Option<String>,
) -> Result<AgentConversationSendResult, String> {
    let _ = priority;
    if input.trim().is_empty() {
        return Err("agent conversation message must not be empty".to_string());
    }
    let mentions = agent_mentions.unwrap_or_default();
    for mention in &mentions {
        let mentioned = agent_core::agent_registry::get(&state.storage, &mention.agent_id)
            .map_err(|error| error.to_string())?;
        if !mention.revision_id.is_empty() && mention.revision_id != mentioned.updated_at {
            return Err(format!(
                "mentioned agent '{}' changed after selection; select it again",
                mentioned.name
            ));
        }
    }
    let mention_ids: Vec<String> = mentions
        .iter()
        .map(|mention| mention.agent_id.clone())
        .collect();
    let room = state.channel_room.clone();
    let channel_id = conversation_id.clone();
    let text = input.clone();
    tokio::task::spawn_blocking(move || {
        room.command(agent_core::ChannelCommand::PostMessage {
            channel_id,
            text,
            mentions: mention_ids,
            idempotency_key: nonempty_idempotency_key(idempotency_key),
            ask_everyone,
        })
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())?;
    let messaging = state.agent_messaging.clone();
    let source = {
        let messaging = messaging.clone();
        let conversation_id = conversation_id.clone();
        tokio::task::spawn_blocking(move || messaging.conversation(&conversation_id))
            .await
            .map_err(|error| format!("load source conversation task failed: {error}"))?
            .map_err(|error| error.to_string())?
    };
    let view = load_agent_conversation_view(
        state.channel_room.clone(),
        messaging,
        state.agent_conversation_runtime.clone(),
        state.session_manager.clone(),
        source,
    )
    .await?;
    let _ = app.emit(
        "channel-list-updated",
        serde_json::json!({ "channel_id": conversation_id }),
    );
    Ok(AgentConversationSendResult {
        view,
        deliveries: Vec::new(),
    })
}

#[tauri::command]
pub async fn stop_channel_run(
    app: AppHandle,
    state: State<'_, AppState>,
    channel_id: String,
    run_id: Option<String>,
) -> Result<agent_core::CommandOutcome, String> {
    let room = state.channel_room.clone();
    let emit_channel_id = channel_id.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        room.command(agent_core::ChannelCommand::StopRun { channel_id, run_id })
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())?;
    let _ = app.emit(
        "channel-list-updated",
        serde_json::json!({ "channel_id": emit_channel_id }),
    );
    Ok(outcome)
}

/// Run a custom agent standalone (outside of a workflow).
#[tauri::command]
pub async fn run_agent_standalone(
    state: State<'_, AppState>,
    app_handle: AppHandle,
    agent_id: String,
    input: String,
    session_id: Option<String>,
) -> Result<String, String> {
    let run_manager = state.run_manager.lock().await;
    let brain = run_manager.brain().clone();
    drop(run_manager);

    let storage = state.storage.clone();
    let def = {
        let s = storage.clone();
        tokio::task::spawn_blocking(move || {
            agent_core::agent_registry::get(&s, &agent_id).map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| format!("task failed: {e}"))??
    };
    let permission_config =
        agent_core::agent_registry::build_permission_config(&def, &brain.config().permissions);
    let session = session_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let runner = agent_core::agent_registry::CustomAgentRunner::new(
        storage,
        brain,
        state.session_manager.clone(),
    );
    let _ = app_handle;
    let cancel_token = agent_core::CancellationToken::new();
    let lease = state
        .active_agent_runs
        .enter(
            def.id.clone(),
            format!("standalone:{}", uuid::Uuid::new_v4()),
            agent_core::AgentRunLane::User,
            cancel_token.clone(),
        )
        .await;
    let result = runner
        .run(agent_core::agent_registry::CustomAgentInvocation {
            agent: def,
            input,
            session_id: session,
            working_dir: None,
            workflow_run_id: None,
            trigger: "manual".to_string(),
            permission_config,
            approval_resolver: None,
            cancel_token,
            event_tx: None,
            subagent_depth: 0,
            context_mode: agent_core::agent_registry::CustomAgentContextMode::Fresh,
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
    lease.finish();
    let result = result.map_err(|error| error.to_string())?;
    Ok(result.output)
}
