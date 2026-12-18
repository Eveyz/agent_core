use agent_core::permission::ApprovalChoice;
use tauri::{AppHandle, State};

use crate::state::AppState;

/// Validate a workflow definition (cycle detection, orphan nodes, missing config).
/// Takes raw node/edge definitions (not a persisted workflow id) so the user
/// can validate before saving.
#[tauri::command]
pub async fn validate_workflow(
    state: State<'_, AppState>,
    nodes: Vec<agent_core::workflow::NodeDef>,
    edges: Vec<agent_core::workflow::EdgeDef>,
) -> Result<agent_core::workflow::ValidationResult, String> {
    let wf = agent_core::workflow::WorkflowDef {
        nodes,
        edges,
        ..Default::default()
    };
    let mut result = agent_core::workflow::validate(&wf);
    for node in &wf.nodes {
        if node.node_type == agent_core::workflow::NodeType::Agent
            && !node.agent_id.is_empty()
            && agent_core::agent_registry::get(&state.storage, &node.agent_id).is_err()
        {
            result.issues.push(agent_core::workflow::ValidationIssue {
                severity: agent_core::workflow::Severity::Error,
                code: "unknown_agent".to_string(),
                message: format!(
                    "Agent node '{}' references an agent that no longer exists",
                    node.label
                ),
                node_ids: vec![node.id.clone()],
            });
        }
    }
    result.valid = !result
        .issues
        .iter()
        .any(|issue| issue.severity == agent_core::workflow::Severity::Error);
    Ok(result)
}

// ── PLAN-0009: Workflow CRUD + Execution ────────────────────────────

#[tauri::command]
pub async fn list_workflow_library(
    state: State<'_, AppState>,
    project_id: Option<String>,
    workspace: Option<String>,
    include_workflow: Option<bool>,
) -> Result<Vec<agent_core::workflow::runtime::WorkflowLibraryEntry>, String> {
    let authoring = state.workflow_authoring.clone();
    let permission = {
        let manager = state.run_manager.lock().await;
        manager.permissions()
    };
    tokio::task::spawn_blocking(move || {
        let _ = authoring.migrate_legacy_workflows_once(&permission);
        if let (Some(project_id), Some(workspace)) = (project_id.as_deref(), workspace.as_deref()) {
            authoring
                .sync_project_library_if_changed(project_id, workspace, &permission)
                .map_err(|error| error.to_string())?;
        }
        authoring
            .catalog(project_id.as_deref(), include_workflow.unwrap_or(false))
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("list workflow library task failed: {error}"))?
}

#[tauri::command]
pub async fn get_workflow_library_entry(
    state: State<'_, AppState>,
    workflow_id: String,
) -> Result<agent_core::workflow::runtime::WorkflowLibraryEntry, String> {
    let authoring = state.workflow_authoring.clone();
    tokio::task::spawn_blocking(move || {
        authoring
            .get_library_entry(&workflow_id)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("get workflow library entry task failed: {error}"))?
}

#[tauri::command]
pub async fn list_workflow_revision_history(
    state: State<'_, AppState>,
    workflow_id: String,
) -> Result<Vec<agent_core::workflow::runtime::PublishedWorkflowReceipt>, String> {
    let authoring = state.workflow_authoring.clone();
    tokio::task::spawn_blocking(move || {
        authoring
            .revisions_for_workflow(&workflow_id)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("list workflow revisions task failed: {error}"))?
}

#[tauri::command]
pub async fn list_runtime_workflow_runs(
    state: State<'_, AppState>,
    workflow_id: String,
    limit: Option<usize>,
) -> Result<Vec<agent_core::workflow::runtime::WorkflowRuntimeRunSummary>, String> {
    let authoring = state.workflow_authoring.clone();
    tokio::task::spawn_blocking(move || {
        authoring
            .runtime_history(&workflow_id, limit.unwrap_or(20))
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("list runtime workflow runs task failed: {error}"))?
}

#[tauri::command]
pub async fn save_workflow_library_draft(
    state: State<'_, AppState>,
    draft_id: String,
    expected_version: u64,
    scope: String,
    project_id: Option<String>,
    workspace: Option<String>,
) -> Result<agent_core::workflow::runtime::WorkflowDraftReceipt, String> {
    use agent_core::workflow::runtime::{SaveWorkflowDraft, WorkflowScope};
    let target_scope = match scope.as_str() {
        "user" => WorkflowScope::User,
        "project" => WorkflowScope::Project {
            project_id: project_id
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "project_id is required for a project workflow".to_string())?,
            workspace: workspace
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "workspace is required for a project workflow".to_string())?,
        },
        other => return Err(format!("unsupported workflow scope: {other}")),
    };
    let authoring = state.workflow_authoring.clone();
    tokio::task::spawn_blocking(move || {
        authoring
            .save_draft(SaveWorkflowDraft {
                request_id: format!("desktop-save:{}", uuid::Uuid::new_v4()),
                draft_id,
                expected_version,
                scope: target_scope,
            })
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("save workflow draft task failed: {error}"))?
}

#[tauri::command]
pub async fn publish_workflow_revision(
    state: State<'_, AppState>,
    draft_id: String,
    expected_version: u64,
) -> Result<agent_core::workflow::runtime::PublishedWorkflowReceipt, String> {
    let authoring = state.workflow_authoring.clone();
    tokio::task::spawn_blocking(move || {
        authoring
            .publish(agent_core::workflow::runtime::PublishWorkflowDraft {
                request_id: format!("desktop-publish:{}", uuid::Uuid::new_v4()),
                draft_id,
                expected_version,
            })
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("publish workflow revision task failed: {error}"))?
}

#[tauri::command]
pub async fn delete_workflow_library_entry(
    state: State<'_, AppState>,
    workflow_id: String,
    expected_version: u64,
) -> Result<(), String> {
    let authoring = state.workflow_authoring.clone();
    tokio::task::spawn_blocking(move || {
        authoring
            .delete_library_entry(&workflow_id, expected_version)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("delete workflow library entry task failed: {error}"))?
}

#[tauri::command]
pub async fn publish_legacy_workflow_for_chat(
    state: State<'_, AppState>,
    legacy_workflow_id: String,
    project_id: String,
    workspace: String,
) -> Result<agent_core::workflow::runtime::PublishedWorkflowReceipt, String> {
    let permission = {
        let manager = state.run_manager.lock().await;
        manager.permissions()
    };
    let storage = state.storage.clone();
    let authoring = state.workflow_authoring.clone();
    tokio::task::spawn_blocking(move || {
        let legacy = agent_core::workflow::get(&storage, &legacy_workflow_id)
            .map_err(|error| error.to_string())?;
        let program = agent_core::workflow::runtime::LegacyWorkflowCompiler::new(storage)
            .compile(&legacy, &permission)
            .map_err(|error| error.to_string())?;
        let request_id = format!("legacy-publish:{}:{}", legacy.id, legacy.updated_at);
        authoring
            .publish_imported_program(
                &request_id,
                legacy.name,
                legacy.description,
                legacy.input_schema,
                program,
                agent_core::workflow::runtime::WorkflowScope::Project {
                    project_id,
                    workspace,
                },
            )
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("publish legacy workflow task failed: {error}"))?
}

#[tauri::command]
pub async fn create_studio_workflow(
    state: State<'_, AppState>,
    draft: agent_core::workflow::runtime::WorkflowDraftSpec,
    scope: Option<String>,
    project_id: Option<String>,
    workspace: Option<String>,
) -> Result<agent_core::workflow::runtime::WorkflowLibraryEntry, String> {
    use agent_core::workflow::runtime::WorkflowScope;
    let target_scope = match scope.as_deref().unwrap_or("user") {
        "project" => match (
            project_id.filter(|v| !v.trim().is_empty()),
            workspace.filter(|v| !v.trim().is_empty()),
        ) {
            (Some(project_id), Some(workspace)) => WorkflowScope::Project {
                project_id,
                workspace,
            },
            _ => WorkflowScope::User,
        },
        _ => WorkflowScope::User,
    };
    let permission = {
        let manager = state.run_manager.lock().await;
        manager.permissions()
    };
    let authoring = state.workflow_authoring.clone();
    tokio::task::spawn_blocking(move || {
        authoring
            .create_studio_workflow(draft, target_scope, &permission)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("create studio workflow task failed: {error}"))?
}

#[tauri::command]
pub async fn save_studio_workflow(
    state: State<'_, AppState>,
    workflow_id: String,
    draft: agent_core::workflow::runtime::WorkflowDraftSpec,
    scope: Option<String>,
    project_id: Option<String>,
    workspace: Option<String>,
) -> Result<agent_core::workflow::runtime::WorkflowLibraryEntry, String> {
    use agent_core::workflow::runtime::WorkflowScope;
    let new_scope = match scope.as_deref() {
        Some("user") => Some(WorkflowScope::User),
        Some("project") => Some(WorkflowScope::Project {
            project_id: project_id
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| "project_id is required for a project workflow".to_string())?,
            workspace: workspace
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| "workspace is required for a project workflow".to_string())?,
        }),
        _ => None,
    };
    let permission = {
        let manager = state.run_manager.lock().await;
        manager.permissions()
    };
    let authoring = state.workflow_authoring.clone();
    tokio::task::spawn_blocking(move || {
        authoring
            .save_studio_workflow(&workflow_id, draft, new_scope, &permission)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("save studio workflow task failed: {error}"))?
}

#[tauri::command]
pub async fn validate_studio_workflow(
    state: State<'_, AppState>,
    draft: agent_core::workflow::runtime::WorkflowDraftSpec,
) -> Result<agent_core::workflow::ValidationResult, String> {
    let permission = {
        let manager = state.run_manager.lock().await;
        manager.permissions()
    };
    let authoring = state.workflow_authoring.clone();
    tokio::task::spawn_blocking(move || Ok(authoring.validate_draft(&draft, &permission)))
        .await
        .map_err(|error| format!("validate studio workflow task failed: {error}"))?
}

#[tauri::command]
pub async fn rename_studio_workflow(
    state: State<'_, AppState>,
    workflow_id: String,
    name: String,
    description: Option<String>,
) -> Result<agent_core::workflow::runtime::WorkflowLibraryEntry, String> {
    let permission = {
        let manager = state.run_manager.lock().await;
        manager.permissions()
    };
    let authoring = state.workflow_authoring.clone();
    tokio::task::spawn_blocking(move || {
        authoring
            .rename_workflow(&workflow_id, name, description, &permission)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("rename studio workflow task failed: {error}"))?
}

#[tauri::command]
pub async fn duplicate_studio_workflow(
    state: State<'_, AppState>,
    workflow_id: String,
    new_name: Option<String>,
    scope: Option<String>,
    project_id: Option<String>,
    workspace: Option<String>,
) -> Result<agent_core::workflow::runtime::WorkflowLibraryEntry, String> {
    use agent_core::workflow::runtime::WorkflowScope;
    let target_scope = match scope.as_deref() {
        Some("user") => Some(WorkflowScope::User),
        Some("project") => match (
            project_id.filter(|v| !v.trim().is_empty()),
            workspace.filter(|v| !v.trim().is_empty()),
        ) {
            (Some(project_id), Some(workspace)) => Some(WorkflowScope::Project {
                project_id,
                workspace,
            }),
            _ => None,
        },
        _ => None,
    };
    let permission = {
        let manager = state.run_manager.lock().await;
        manager.permissions()
    };
    let authoring = state.workflow_authoring.clone();
    tokio::task::spawn_blocking(move || {
        authoring
            .duplicate_workflow(&workflow_id, new_name, target_scope, &permission)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("duplicate studio workflow task failed: {error}"))?
}

#[tauri::command]
pub async fn run_studio_workflow(
    state: State<'_, AppState>,
    workflow_id: String,
    draft: Option<agent_core::workflow::runtime::WorkflowDraftSpec>,
    input: Option<serde_json::Value>,
    session_id: Option<String>,
    project_id: Option<String>,
    workspace: Option<String>,
) -> Result<agent_core::workflow::runtime::StartReceipt, String> {
    use agent_core::workflow::runtime::{RunScope, StartRun, WorkflowRuntime, WorkflowSource};
    let permission_ceiling = {
        let manager = state.run_manager.lock().await;
        manager.permissions()
    };
    let authoring = state.workflow_authoring.clone();
    let wid = workflow_id.clone();
    let perm_clone = permission_ceiling.clone();
    let spec = tokio::task::spawn_blocking(move || {
        let target_draft = match draft {
            Some(d) => d,
            None => authoring
                .get_library_entry(&wid)?
                .workflow
                .ok_or_else(|| anyhow::anyhow!("workflow '{wid}' has no editable draft"))?,
        };
        authoring.compile(&target_draft, &perm_clone)
    })
    .await
    .map_err(|error| format!("compile studio workflow task failed: {error}"))?
    .map_err(|error| error.to_string())?;

    let resolved_session = session_id
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let resolved_workspace = workspace
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_default();
    let resolved_project = project_id
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_default();

    state
        .workflow_runtime
        .start(StartRun {
            request_id: format!("studio-run:{workflow_id}:{}", uuid::Uuid::new_v4()),
            source: WorkflowSource::Inline(spec),
            input: input.unwrap_or_else(|| serde_json::json!({})),
            scope: RunScope {
                session_id: resolved_session,
                continuation_key: workflow_id,
                project_id: resolved_project,
                workspace: resolved_workspace,
                permission_ceiling: Some(permission_ceiling),
                trigger: "workflow_studio".to_string(),
                ..Default::default()
            },
        })
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn send_workflow_signal(
    state: State<'_, AppState>,
    run_id: String,
    signal_name: String,
    payload: Option<serde_json::Value>,
) -> Result<agent_core::workflow::runtime::CommandReceipt, String> {
    use agent_core::workflow::runtime::{RunId, WorkflowCommand, WorkflowRuntime};
    state
        .workflow_runtime
        .command(
            &RunId(run_id),
            WorkflowCommand::Signal {
                command_id: uuid::Uuid::new_v4().to_string(),
                name: signal_name,
                payload: payload.unwrap_or_else(|| serde_json::json!({ "approved": true })),
            },
        )
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn pause_workflow_run(
    state: State<'_, AppState>,
    run_id: String,
) -> Result<agent_core::workflow::runtime::CommandReceipt, String> {
    use agent_core::workflow::runtime::{RunId, WorkflowCommand, WorkflowRuntime};
    state
        .workflow_runtime
        .command(
            &RunId(run_id),
            WorkflowCommand::Pause {
                command_id: uuid::Uuid::new_v4().to_string(),
            },
        )
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn resume_workflow_run(
    state: State<'_, AppState>,
    run_id: String,
) -> Result<agent_core::workflow::runtime::CommandReceipt, String> {
    use agent_core::workflow::runtime::{RunId, WorkflowCommand, WorkflowRuntime};
    state
        .workflow_runtime
        .command(
            &RunId(run_id),
            WorkflowCommand::Resume {
                command_id: uuid::Uuid::new_v4().to_string(),
            },
        )
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn resolve_workflow_tool_approval(
    state: State<'_, AppState>,
    prompt_id: String,
    choice: String,
) -> Result<bool, String> {
    let parsed = match choice.as_str() {
        "allow" | "allow_once" => ApprovalChoice::AllowOnce,
        "allow_session" => ApprovalChoice::AllowSession,
        "allow_always" | "allow_persistent" => ApprovalChoice::AllowPersistent,
        "deny_persistent" => ApprovalChoice::DenyPersistent,
        _ => ApprovalChoice::Deny,
    };
    Ok(state.workflow_approval_resolver.resolve(&prompt_id, parsed))
}

#[tauri::command]
pub async fn run_published_workflow(
    state: State<'_, AppState>,
    workflow_id: String,
    revision_id: Option<String>,
    input: Option<serde_json::Value>,
    session_id: Option<String>,
    project_id: Option<String>,
    workspace: Option<String>,
) -> Result<agent_core::workflow::runtime::StartReceipt, String> {
    use agent_core::workflow::runtime::{RunScope, StartRun, WorkflowRuntime, WorkflowSource};
    let revision = state
        .workflow_authoring
        .resolve_published_revision(&workflow_id, revision_id.as_deref())
        .map_err(|error| error.to_string())?;
    let permission_ceiling = {
        let manager = state.run_manager.lock().await;
        manager.permissions()
    };
    state
        .workflow_runtime
        .start(StartRun {
            request_id: format!("desktop-library-run:{}", uuid::Uuid::new_v4()),
            source: WorkflowSource::Published(revision.revision_id),
            input: input.unwrap_or_else(|| serde_json::json!({})),
            scope: RunScope {
                session_id: session_id.unwrap_or_default(),
                project_id: project_id.unwrap_or_default(),
                permission_ceiling: Some(permission_ceiling),
                workspace: workspace.unwrap_or_default(),
                trigger: "workflow_library".to_string(),
                ..Default::default()
            },
        })
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn create_workflow(
    state: State<'_, AppState>,
    name: String,
    description: Option<String>,
) -> Result<agent_core::workflow::WorkflowDef, String> {
    let storage = state.storage.clone();
    let wf = agent_core::workflow::WorkflowDef {
        name,
        description: description.unwrap_or_default(),
        ..Default::default()
    };
    tokio::task::spawn_blocking(move || {
        agent_core::workflow::create(&storage, &wf).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("create_workflow task failed: {e}"))?
}

#[tauri::command]
pub async fn list_workflows(
    state: State<'_, AppState>,
) -> Result<Vec<agent_core::workflow::WorkflowDef>, String> {
    let storage = state.storage.clone();
    tokio::task::spawn_blocking(move || {
        agent_core::workflow::list(&storage).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("list_workflows task failed: {e}"))?
}

#[tauri::command]
pub async fn get_workflow(
    state: State<'_, AppState>,
    id: String,
) -> Result<agent_core::workflow::WorkflowDef, String> {
    let storage = state.storage.clone();
    tokio::task::spawn_blocking(move || {
        agent_core::workflow::get(&storage, &id).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("get_workflow task failed: {e}"))?
}

#[tauri::command]
pub async fn save_workflow(
    state: State<'_, AppState>,
    id: String,
    name: String,
    description: Option<String>,
    nodes: Vec<agent_core::workflow::NodeDef>,
    edges: Vec<agent_core::workflow::EdgeDef>,
    trust_mode: Option<String>,
    max_concurrent: Option<usize>,
    on_node_failure: Option<String>,
    input_schema: Option<serde_json::Value>,
    config: Option<serde_json::Value>,
) -> Result<agent_core::workflow::WorkflowDef, String> {
    let storage = state.storage.clone();
    let wf = agent_core::workflow::WorkflowDef {
        id,
        name,
        description: description.unwrap_or_default(),
        input_schema: input_schema.unwrap_or_else(|| serde_json::json!({})),
        trust_mode: trust_mode
            .as_deref()
            .map(agent_core::workflow::TrustMode::from_str)
            .unwrap_or_default(),
        max_concurrent: max_concurrent.unwrap_or(3),
        on_node_failure: on_node_failure
            .as_deref()
            .map(agent_core::workflow::OnNodeFailure::from_str)
            .unwrap_or_default(),
        config: config.unwrap_or_else(|| serde_json::json!({})),
        nodes,
        edges,
        created_at: String::new(),
        updated_at: String::new(),
    };
    tokio::task::spawn_blocking(move || {
        agent_core::workflow::save(&storage, &wf).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("save_workflow task failed: {e}"))?
}

#[tauri::command]
pub async fn delete_workflow(state: State<'_, AppState>, id: String) -> Result<(), String> {
    let storage = state.storage.clone();
    tokio::task::spawn_blocking(move || {
        agent_core::workflow::delete(&storage, &id).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("delete_workflow task failed: {e}"))?
}

/// Start a saved workflow on the durable runtime and return its stable Run ID.
#[tauri::command]
pub async fn run_workflow(
    state: State<'_, AppState>,
    _app_handle: AppHandle,
    workflow_id: String,
    input: Option<serde_json::Value>,
    session_id: Option<String>,
) -> Result<serde_json::Value, String> {
    use agent_core::workflow::runtime::{
        LegacyWorkflowCompiler, RunScope, StartRun, WorkflowRuntime, WorkflowSource,
    };

    let storage = state.storage.clone();
    let wf = {
        let s = storage.clone();
        let wid = workflow_id.clone();
        tokio::task::spawn_blocking(move || {
            agent_core::workflow::get(&s, &wid).map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| format!("task failed: {e}"))??
    };

    let run_manager = state.run_manager.lock().await;
    let caller_permission = run_manager.permissions();
    drop(run_manager);
    let session = session_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let workspace = {
        let session_manager = state.session_manager.clone();
        let session_id = session.clone();
        tokio::task::spawn_blocking(move || {
            session_manager
                .get_meta(&session_id)
                .ok()
                .flatten()
                .map(|meta| meta.cwd)
                .unwrap_or_default()
        })
        .await
        .map_err(|error| format!("resolve workflow workspace task failed: {error}"))?
    };
    let spec = LegacyWorkflowCompiler::new(storage)
        .compile(&wf, &caller_permission)
        .map_err(|error| error.to_string())?;
    let receipt = state
        .workflow_runtime
        .start(StartRun {
            request_id: format!("saved-workflow:{workflow_id}:{}", uuid::Uuid::new_v4()),
            source: WorkflowSource::Inline(spec),
            input: input.unwrap_or_else(|| serde_json::json!({})),
            scope: RunScope {
                session_id: session,
                continuation_key: workflow_id,
                workspace,
                trigger: "saved_workflow".to_string(),
                ..Default::default()
            },
        })
        .await
        .map_err(|error| error.to_string())?;
    serde_json::to_value(receipt).map_err(|error| error.to_string())
}

/// Cancel a running workflow.
#[tauri::command]
pub async fn cancel_workflow_run(state: State<'_, AppState>, run_id: String) -> Result<(), String> {
    use agent_core::workflow::runtime::{RunId, WorkflowCommand, WorkflowRuntime};
    state
        .workflow_runtime
        .command(
            &RunId(run_id),
            WorkflowCommand::Cancel {
                command_id: uuid::Uuid::new_v4().to_string(),
                reason: "cancelled by user".to_string(),
            },
        )
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn observe_workflow_run(
    state: State<'_, AppState>,
    run_id: String,
    after_sequence: Option<u64>,
) -> Result<agent_core::workflow::runtime::RunObservation, String> {
    use agent_core::workflow::runtime::{ObserveRun, RunId, WorkflowRuntime};
    state
        .workflow_runtime
        .observe(ObserveRun {
            run_id: RunId(run_id),
            after_sequence,
        })
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn list_workflow_runs(
    state: State<'_, AppState>,
    workflow_id: String,
    limit: Option<usize>,
) -> Result<Vec<agent_core::workflow::WorkflowRun>, String> {
    let storage = state.storage.clone();
    let limit = limit.unwrap_or(20);
    tokio::task::spawn_blocking(move || {
        agent_core::workflow::list_runs(&storage, &workflow_id, limit).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("list_workflow_runs task failed: {e}"))?
}

#[tauri::command]
pub async fn list_canvas_workflow_runs(
    state: State<'_, AppState>,
    workflow_id: String,
    limit: Option<usize>,
) -> Result<Vec<agent_core::workflow::runtime::WorkflowRuntimeRunSummary>, String> {
    let authoring = state.workflow_authoring.clone();
    let limit = limit.unwrap_or(20);
    tokio::task::spawn_blocking(move || {
        authoring
            .runtime_history_for_continuation_key(&workflow_id, limit)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("list canvas workflow runs task failed: {error}"))?
}

#[tauri::command]
pub async fn get_workflow_run_results(
    state: State<'_, AppState>,
    run_id: String,
) -> Result<Vec<agent_core::workflow::WorkflowRunNodeResult>, String> {
    let storage = state.storage.clone();
    tokio::task::spawn_blocking(move || {
        agent_core::workflow::get_run_node_results(&storage, &run_id).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("get_workflow_run_results task failed: {e}"))?
}

// ── PLAN-0009 Phase 6: Skill Draft Generation (Experimental) ────────
