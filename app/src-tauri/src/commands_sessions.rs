use agent_core::RunState;
use tauri::State;

use crate::state::AppState;

/// Snapshot of active + parked plans for UI hydrate.
#[derive(serde::Serialize)]
pub(crate) struct PlansSnapshotDto {
    active_plan_id: Option<String>,
    active_plan_title: Option<String>,
    items: Vec<TodoItemDto>,
    parked: Vec<ParkedPlanDto>,
    plans: Vec<PlanDetailDto>,
}

#[derive(serde::Serialize)]
struct TodoItemDto {
    id: String,
    description: String,
    status: String,
}

#[derive(serde::Serialize)]
struct ParkedPlanDto {
    id: String,
    title: String,
    completed: usize,
    total: usize,
    updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_prompt_id: Option<String>,
}

#[derive(serde::Serialize)]
struct PlanDetailDto {
    id: String,
    title: String,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_prompt_id: Option<String>,
    updated_at: String,
    items: Vec<TodoItemDto>,
}

fn todo_item_dto(i: &agent_core::TodoItem) -> TodoItemDto {
    TodoItemDto {
        id: i.id.clone(),
        description: i.description.clone(),
        status: i.status.to_string(),
    }
}

fn plans_snapshot_dto(store: &agent_core::SessionPlanStore, session_id: &str) -> PlansSnapshotDto {
    let snap = store.snapshot(Some(session_id));
    PlansSnapshotDto {
        active_plan_id: snap.active_plan_id,
        active_plan_title: snap.active_plan_title,
        items: snap.items.iter().map(todo_item_dto).collect(),
        parked: snap
            .parked
            .iter()
            .map(|p| ParkedPlanDto {
                id: p.id.clone(),
                title: p.title.clone(),
                completed: p.completed,
                total: p.total,
                updated_at: p.updated_at.clone(),
                source_prompt_id: p.source_prompt_id.clone(),
            })
            .collect(),
        plans: snap
            .plans
            .iter()
            .map(|p| PlanDetailDto {
                id: p.id.clone(),
                title: p.title.clone(),
                status: p.status.clone(),
                source_prompt_id: p.source_prompt_id.clone(),
                updated_at: p.updated_at.clone(),
                items: p.items.iter().map(todo_item_dto).collect(),
            })
            .collect(),
    }
}

/// Load durable plans for a session (for TodoPanel hydrate after app restart).
#[tauri::command]
pub async fn get_session_plans(
    state: State<'_, AppState>,
    session_id: String,
) -> Result<PlansSnapshotDto, String> {
    let manager = state.run_manager.lock().await;
    Ok(plans_snapshot_dto(manager.todo_store(), &session_id))
}

/// Resume a parked plan (or resolve continue if plan_id empty).
#[tauri::command]
pub async fn resume_session_plan(
    state: State<'_, AppState>,
    session_id: String,
    plan_id: Option<String>,
) -> Result<PlansSnapshotDto, String> {
    let manager = state.run_manager.lock().await;
    let store = manager.todo_store();
    if let Some(id) = plan_id.filter(|s| !s.is_empty()) {
        store.activate(Some(&session_id), &id).map_err(|e| e)?;
    } else {
        match store.resolve_continue(Some(&session_id)) {
            agent_core::ContinueResolution::Activated { .. }
            | agent_core::ContinueResolution::NothingParked => {}
            agent_core::ContinueResolution::Choose(_) => {
                return Err("Multiple parked plans — pass plan_id to resume a specific one".into());
            }
        }
    }
    Ok(plans_snapshot_dto(store, &session_id))
}

/// Cancel (drop) a plan by id, or park the active plan when plan_id is null.
#[tauri::command]
pub async fn cancel_session_plan(
    state: State<'_, AppState>,
    session_id: String,
    plan_id: Option<String>,
) -> Result<PlansSnapshotDto, String> {
    let manager = state.run_manager.lock().await;
    let store = manager.todo_store();
    if let Some(id) = plan_id.filter(|s| !s.is_empty()) {
        store.cancel(Some(&session_id), &id).map_err(|e| e)?;
    } else {
        let _ = store.park_active(Some(&session_id));
    }
    Ok(plans_snapshot_dto(store, &session_id))
}

/// Clear all plans for a session (`/plan clear`).
#[tauri::command]
pub async fn clear_session_plans(
    state: State<'_, AppState>,
    session_id: String,
) -> Result<PlansSnapshotDto, String> {
    let manager = state.run_manager.lock().await;
    manager.todo_store().clear_session(&session_id);
    Ok(plans_snapshot_dto(manager.todo_store(), &session_id))
}

/// Get the state of a Run.
#[tauri::command]
pub async fn get_run_state(state: State<'_, AppState>, run_id: String) -> Result<RunState, String> {
    let manager = state.run_manager.lock().await;
    manager.run_state(&run_id).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn get_context_usage(
    state: State<'_, AppState>,
    session_id: Option<String>,
    run_id: Option<String>,
) -> Result<agent_core::ContextUsageSnapshot, String> {
    {
        let manager = state.run_manager.lock().await;
        if let Some(rid) = run_id.as_deref() {
            if let Some(snap) = manager.context_usage_for_run(rid).await {
                return Ok(snap);
            }
        }
        if let Some(sid) = session_id.as_deref() {
            if let Some(snap) = manager.context_usage_for_session(sid).await {
                // Live / just-finished run has a real snapshot — use it.
                if snap.used_tokens > 0 || !snap.segments.is_empty() {
                    return Ok(snap);
                }
            }
        } else {
            return Ok(agent_core::ContextUsageSnapshot::empty(
                manager.current_max_context_tokens(),
            ));
        }
    }

    // Idle / old session: no in-memory Run — first read the persisted lightweight
    // `usage_snapshot_json` (<2 KB, <0.2ms, zero full-transcript deserialization).
    let sid = session_id.ok_or_else(|| "session_id required".to_string())?;
    let (brain, active_model_id, active_max_context) = {
        let manager = state.run_manager.lock().await;
        (
            manager.brain().clone(),
            manager.current_model_id(),
            manager.current_max_context_tokens(),
        )
    };
    {
        let sm = state.session_manager.clone();
        let sid_owned = sid.clone();
        if let Ok(Some(mut cached)) =
            tokio::task::spawn_blocking(move || sm.load_usage_snapshot(&sid_owned))
                .await
                .map_err(|e| format!("usage snapshot task failed: {e}"))?
        {
            if cached.used_tokens > 0 || !cached.segments.is_empty() {
                cached.max_context_tokens = active_max_context;
                return Ok(cached);
            }
        }
    }

    // Legacy fallback (sessions saved before schema v6 or rewound): compute once
    // off the async runtime and WITHOUT holding `state.run_manager.lock()`,
    // then persist the lightweight snapshot for instant future clicks.
    let sm = state.session_manager.clone();
    let sid_owned = sid.clone();
    let snapshot = tokio::task::spawn_blocking(move || {
        let messages = sm.model_context_messages_for_usage(&sid_owned, &active_model_id);
        let snap = agent_core::RunManager::estimate_usage_from_brain(
            &brain,
            active_max_context,
            &messages,
        );
        if snap.used_tokens > 0 || !snap.segments.is_empty() {
            let _ = sm.save_usage_snapshot(&sid_owned, &snap);
        }
        snap
    })
    .await
    .map_err(|e| format!("context usage fallback task failed: {e}"))?;

    Ok(snapshot)
}

#[derive(serde::Serialize)]
pub(crate) struct CompactSessionResponse {
    strategy: String,
    tokens_before: usize,
    tokens_after: usize,
    compacted: bool,
}

/// Manually compact a session's model window (leaving the full canonical
/// transcript untouched for UI history). Invoked by `/compact [focus]`.
#[tauri::command]
pub async fn compact_session_context(
    state: State<'_, AppState>,
    session_id: String,
    focus: Option<String>,
) -> Result<CompactSessionResponse, String> {
    let (brain, client, model_id, max_context) = {
        let manager = state.run_manager.lock().await;
        if manager.has_active_run_for_session(&session_id).await {
            return Err(
                "Cannot compact while a turn is running; wait for it to finish.".to_string(),
            );
        }
        let brain = manager.brain().clone();
        let model_cfg = brain
            .current_model_config()
            .map_err(|e| format!("failed to resolve active model: {e}"))?;
        let client = brain
            .build_client()
            .map_err(|e| format!("failed to build model client: {e}"))?;
        (
            brain,
            client,
            model_cfg.model_id,
            model_cfg.max_context_tokens,
        )
    };

    let sm = state.session_manager.clone();
    let sid_load = session_id.clone();
    let model_id_load = model_id.clone();
    let (full_transcript, full_hash, model_window) = tokio::task::spawn_blocking(move || {
        let Some(loaded) = sm.resume_messages_arc(&sid_load).ok().flatten() else {
            return (Vec::new(), String::new(), Vec::new());
        };
        let hash = loaded.prefix_sha256();
        let window = sm
            .load_model_window_checkpoint_arc(
                &sid_load,
                &loaded.messages,
                &model_id_load,
                Some(&hash),
            )
            .ok()
            .flatten()
            .unwrap_or_else(|| loaded.messages.iter().map(|m| (**m).clone()).collect());
        (loaded.messages, hash, window)
    })
    .await
    .map_err(|e| format!("failed to load session for compaction: {e}"))?;

    if model_window.is_empty() {
        return Ok(CompactSessionResponse {
            strategy: "noop".to_string(),
            tokens_before: 0,
            tokens_after: 0,
            compacted: false,
        });
    }

    let mut ctx = agent_core::ContextEngine::new(&brain.identity_text(), max_context);
    let perm = format!("{:?}", brain.build_permission_policy().mode());
    ctx.set_principles(&brain.principles_text(&perm));
    let registry = brain.build_tool_registry(brain.mode());
    let defs = registry.tool_definitions();
    ctx.set_tool_definitions_tokens(&defs);

    let mut ledger = agent_core::FileLedger::new();
    ledger.seed_from_messages(&model_window);
    for msg in model_window {
        ctx.add(msg);
    }

    let outcome =
        agent_core::compact_context_now(&mut ctx, &client, &ledger, focus.as_deref()).await;

    if outcome.compacted {
        let sm = state.session_manager.clone();
        let sid_save = session_id.clone();
        let model_id_save = model_id.clone();
        let compacted_window = ctx.raw_messages().to_vec();
        let updated_usage = ctx.usage_snapshot();
        tokio::task::spawn_blocking(move || {
            sm.save_model_window_checkpoint_arc(
                &sid_save,
                &model_id_save,
                &full_transcript,
                &compacted_window,
                (!full_hash.is_empty()).then_some(full_hash.as_str()),
            )?;
            let _ = sm.save_usage_snapshot(&sid_save, &updated_usage);
            Ok::<(), anyhow::Error>(())
        })
        .await
        .map_err(|e| format!("checkpoint save task failed: {e}"))?
        .map_err(|e| format!("failed to persist compacted model window: {e}"))?;

        let manager = state.run_manager.lock().await;
        manager.drop_completed_runs_for_session(&session_id).await;
    }

    Ok(CompactSessionResponse {
        strategy: outcome.strategy,
        tokens_before: outcome.tokens_before,
        tokens_after: outcome.tokens_after,
        compacted: outcome.compacted,
    })
}

#[tauri::command]
pub async fn create_session(
    state: State<'_, AppState>,
    project_id: String,
    workspace_mode: Option<String>,
) -> Result<agent_core::SessionMeta, String> {
    let model = {
        let manager = state.run_manager.lock().await;
        manager.brain().current_model_name().to_string()
    };
    let requested_mode = workspace_mode
        .as_deref()
        .map(agent_core::SessionWorkspaceMode::parse)
        .unwrap_or(agent_core::SessionWorkspaceMode::Direct);
    let pm = state.project_manager.clone();
    let sm = state.session_manager.clone();
    tokio::task::spawn_blocking(move || {
        let messages: Vec<agent_core::types::Message> = vec![];
        let project = {
            let pm = pm.lock();
            pm.get(&project_id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "Project not found".to_string())?
        };
        let session_id = uuid::Uuid::new_v4().to_string();
        let (cwd, effective_mode, isolation_kind, branch, base_commit, source_project_path) =
            if project_id == "__adhoc_chat__" {
                let session_cwd = agent_core::paths::session_dir(&session_id);
                std::fs::create_dir_all(&session_cwd)
                    .map_err(|e| format!("Failed to create session directory: {e}"))?;
                (
                    session_cwd.to_string_lossy().to_string(),
                    agent_core::SessionWorkspaceMode::Direct,
                    agent_core::IsolationKind::None,
                    None,
                    None,
                    None,
                )
            } else if requested_mode == agent_core::SessionWorkspaceMode::Isolated {
                let meta_dir = agent_core::paths::session_worktree_meta_dir(&session_id);
                let ws_dir = agent_core::paths::session_worktree_dir(&session_id);
                let prov = agent_core::workspace_isolation::provision_isolated_workspace(
                    std::path::Path::new(&project.path),
                    &meta_dir,
                    &ws_dir,
                    "chat",
                    &session_id,
                )
                .map_err(|e| format!("Failed to create isolated workspace: {e}"))?;
                (
                    prov.workspace_dir.to_string_lossy().to_string(),
                    agent_core::SessionWorkspaceMode::Isolated,
                    prov.isolation_kind,
                    prov.branch,
                    prov.base_commit,
                    Some(project.path.clone()),
                )
            } else {
                (
                    project.path.clone(),
                    agent_core::SessionWorkspaceMode::Direct,
                    agent_core::IsolationKind::None,
                    None,
                    None,
                    Some(project.path.clone()),
                )
            };

        if let Err(err) = sm.save_with_project(
            Some(&session_id),
            &messages,
            &cwd,
            &model,
            Some(&project_id),
        ) {
            if effective_mode == agent_core::SessionWorkspaceMode::Isolated {
                let meta_dir = agent_core::paths::session_worktree_meta_dir(&session_id);
                agent_core::workspace_isolation::cleanup_isolated_workspace(
                    isolation_kind,
                    source_project_path.as_deref(),
                    std::path::Path::new(&cwd),
                    &meta_dir,
                    branch.as_deref(),
                    &session_id,
                );
            }
            return Err(err.to_string());
        }

        let _ = sm.set_workspace_isolation(
            &session_id,
            effective_mode,
            isolation_kind,
            branch.as_deref(),
            base_commit.as_deref(),
            source_project_path.as_deref(),
        );
        let _ = sm.rename(&session_id, "New Session");
        let meta = sm
            .get_meta(&session_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Session not found after creation".to_string())?;
        Ok(meta)
    })
    .await
    .map_err(|e| format!("create_session task failed: {e}"))?
}

#[tauri::command]
pub async fn list_session_artifacts(
    state: State<'_, AppState>,
    session_id: String,
) -> Result<Vec<agent_core::SessionArtifact>, String> {
    let sm = state.session_manager.clone();
    tokio::task::spawn_blocking(move || sm.list_artifacts(&session_id).map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("list_session_artifacts task failed: {e}"))?
}

#[tauri::command]
pub async fn read_session_file(
    state: State<'_, AppState>,
    session_id: String,
    path: String,
) -> Result<String, String> {
    let sm = state.session_manager.clone();
    tokio::task::spawn_blocking(move || {
        let resolved = sm
            .resolve_session_file_path(&session_id, &path)
            .map_err(|e| e.to_string())?;
        std::fs::read_to_string(&resolved)
            .map_err(|e| format!("Failed to read file '{}': {e}", resolved.display()))
    })
    .await
    .map_err(|e| format!("read_session_file task failed: {e}"))?
}

#[tauri::command]
pub async fn get_session_workspace_changes(
    state: State<'_, AppState>,
    session_id: String,
) -> Result<Vec<agent_core::WorkspaceDiffEntry>, String> {
    let sm = state.session_manager.clone();
    tokio::task::spawn_blocking(move || {
        sm.get_workspace_changes(&session_id)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("get_session_workspace_changes task failed: {e}"))?
}

#[tauri::command]
pub async fn apply_session_changes_back(
    state: State<'_, AppState>,
    session_id: String,
) -> Result<agent_core::ApplyBackReport, String> {
    let sm_lookup = state.session_manager.clone();
    let sid_lookup = session_id.clone();
    let source_root = tokio::task::spawn_blocking(move || {
        sm_lookup
            .get_meta(&sid_lookup)
            .map_err(|e| e.to_string())
            .map(|opt| opt.map(|m| m.source_project_path).unwrap_or_default())
    })
    .await
    .map_err(|e| format!("apply_session_changes_back lookup failed: {e}"))??;

    // Acquire an exclusive workspace lease on the target project directory so
    // Apply Back never races with a Direct chat or Channel writing to it.
    let cancel = agent_core::CancellationToken::new();
    let _lease = if !source_root.trim().is_empty() && std::path::Path::new(&source_root).is_dir() {
        Some(
            state
                .channel_workspace_leases
                .acquire(
                    std::path::Path::new(&source_root),
                    agent_core::WorkspaceAccess::Write,
                    &cancel,
                )
                .await
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let sm = state.session_manager.clone();
    tokio::task::spawn_blocking(move || {
        sm.apply_workspace_changes_back(&session_id)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("apply_session_changes_back task failed: {e}"))?
}

#[tauri::command]
pub async fn delete_session(
    state: State<'_, AppState>,
    session_id: String,
) -> Result<bool, String> {
    let memory = {
        let manager = state.run_manager.lock().await;
        manager.todo_store().remove_session(&session_id);
        manager.brain().clear_skill_session(&session_id);
        manager.brain().memory().cloned()
    };
    let authoring = state.workflow_authoring.clone();
    let cleanup_session_id = session_id.clone();
    tokio::task::spawn_blocking(move || {
        authoring
            .delete_transient_for_session(&cleanup_session_id)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("workflow cleanup task failed: {error}"))??;
    let sm = state.session_manager.clone();
    tokio::task::spawn_blocking(move || {
        let (deleted, evicted_recall_ids) = sm
            .delete_returning_recall_ids(&session_id)
            .map_err(|e| e.to_string())?;
        if !evicted_recall_ids.is_empty() {
            if let Some(mem) = memory {
                mem.lock().evict_ids(&evicted_recall_ids);
            }
        }
        Ok(deleted)
    })
    .await
    .map_err(|e| format!("delete_session task failed: {e}"))?
}

#[tauri::command]
pub async fn rename_session(
    state: State<'_, AppState>,
    session_id: String,
    new_title: String,
) -> Result<bool, String> {
    let sm = state.session_manager.clone();
    tokio::task::spawn_blocking(move || {
        sm.rename(&session_id, &new_title)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("rename_session task failed: {e}"))?
}

#[tauri::command]
pub async fn retry_session_from_prompt(
    state: State<'_, AppState>,
    session_id: String,
    prompt_id: String,
) -> Result<(), String> {
    let sm = state.session_manager.clone();
    tokio::task::spawn_blocking(move || sm.truncate_before_prompt(&session_id, &prompt_id))
        .await
        .map_err(|e| format!("retry rewind task failed: {e}"))?
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn resume_session(
    state: State<'_, AppState>,
    session_id: String,
    limit: Option<usize>,
    before_turn_index: Option<u32>,
) -> Result<agent_core::SessionPage, String> {
    let sm = state.session_manager.clone();
    let page_limit = limit.unwrap_or(4);
    let page = tokio::task::spawn_blocking(move || {
        sm.resume_page(&session_id, before_turn_index, page_limit)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Session not found".to_string())
    })
    .await
    .map_err(|e| format!("resume_session task failed: {e}"))??;

    Ok(page)
}

// ── Project commands ─────────────────────────────────────────────────
