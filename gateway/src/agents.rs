//! Agent endpoints — create / list / get / archive / unarchive / delete.

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::models::{
    AgentDetail, AgentSummary, CreateAgentRequest, CreateAgentResponse, CreateRunRequest,
    ListAgentsResponse, WorkspaceView,
};
use crate::runs::start_run_on_agent;
use crate::state::AppState;
use crate::store::AgentRecord;
use crate::workspace;
use axum::Json;
use axum::extract::{Path, Query, State};
use chrono::Utc;
use serde::Deserialize;
use std::collections::HashSet;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListAgentsQuery {
    pub limit: Option<usize>,
    pub cursor: Option<String>,
    #[serde(default = "default_include_archived")]
    pub include_archived: bool,
}

fn default_include_archived() -> bool {
    true
}

pub async fn create_agent(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<CreateAgentRequest>,
) -> Result<Json<CreateAgentResponse>, ApiError> {
    if body.prompt.text.trim().is_empty() {
        return Err(ApiError::BadRequest("prompt.text is required".into()));
    }

    let agent_id = body
        .agent_id
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    if state.agent_store.get(&agent_id)?.is_some() {
        return Err(ApiError::Conflict(format!(
            "agent {agent_id} already exists"
        )));
    }

    let mut registry_def = None;
    if let Some(storage) = state.registry_storage().await {
        let lookup_id = agent_id.clone();
        if let Ok(Ok(def)) = tokio::task::spawn_blocking(move || {
            agent_core::agent_registry::get(&storage, &lookup_id)
        })
        .await
        {
            registry_def = Some(def);
        }
    }

    // Resolve requested model without mutating the shared Brain / RunManager.
    let (model_name, explicit_model) = {
        let rm = state.run_manager.lock().await;
        if let Some(ref model) = body.model {
            let resolved = rm.config().resolve_model_name(&model.id).ok_or_else(|| {
                ApiError::BadRequest(format!("invalid model: '{}' not found in config", model.id))
            })?;
            (resolved.clone(), Some(resolved))
        } else if let Some(ref def) = registry_def
            && !def.model.trim().is_empty()
        {
            let resolved = rm
                .config()
                .resolve_model_name(&def.model)
                .unwrap_or_else(|| def.model.clone());
            (resolved.clone(), Some(resolved))
        } else {
            (rm.brain().current_model_name().to_string(), None)
        }
    };

    let provisioned = workspace::provision(&agent_id, body.env.as_ref(), &body.repos).await?;
    let cwd = provisioned.record.path.clone();

    let name = body
        .name
        .clone()
        .or_else(|| {
            registry_def
                .as_ref()
                .map(|d| d.name.clone())
                .filter(|n| !n.trim().is_empty())
        })
        .unwrap_or_else(|| truncate_name(&body.prompt.text));

    // Create durable session (agent id == session id).
    let sm = state.session_manager.clone();
    let sid = agent_id.clone();
    let cwd_clone = cwd.clone();
    let model_clone = model_name.clone();
    let title = name.clone();
    tokio::task::spawn_blocking(move || {
        sm.save(Some(&sid), &[], &cwd_clone, &model_clone)?;
        let _ = sm.rename(&sid, &title);
        anyhow::Ok(())
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .map_err(|e| ApiError::Internal(e.to_string()))?;

    let now = Utc::now().to_rfc3339();
    let mut record = AgentRecord {
        id: agent_id.clone(),
        name: name.clone(),
        status: "ACTIVE".into(),
        created_at: now.clone(),
        updated_at: now,
        latest_run_id: None,
        workspace: provisioned.record,
        repos: provisioned.repos,
        mode: body.mode.clone(),
        model: explicit_model,
        run_ids: Vec::new(),
        runs: Default::default(),
    };
    state.agent_store.save(&record)?;

    let run = start_run_on_agent(
        &state,
        &mut record,
        &CreateRunRequest {
            prompt: body.prompt,
            mode: body.mode,
        },
    )
    .await?;

    Ok(Json(CreateAgentResponse {
        agent: record.to_detail(),
        run,
    }))
}

pub async fn list_agents(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<ListAgentsQuery>,
) -> Result<Json<ListAgentsResponse>, ApiError> {
    let limit = q.limit.unwrap_or(20).clamp(1, 100);
    let stored = state.agent_store.list(q.include_archived)?;
    let mut seen: HashSet<String> = stored.iter().map(|a| a.id.clone()).collect();
    let mut items: Vec<AgentSummary> = stored.iter().map(|a| a.to_summary()).collect();

    if let Some(storage) = state.registry_storage().await
        && let Ok(Ok(defs)) =
            tokio::task::spawn_blocking(move || agent_core::agent_registry::list(&storage)).await
    {
        for def in defs {
            if seen.insert(def.id.clone()) {
                items.push(AgentSummary {
                    id: def.id,
                    name: def.name,
                    status: "ACTIVE".into(),
                    created_at: def.created_at,
                    updated_at: def.updated_at,
                    latest_run_id: None,
                });
            }
        }
    }

    items.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.id.cmp(&b.id))
    });

    if let Some(cursor) = q.cursor.as_deref()
        && let Some(pos) = items.iter().position(|a| a.id == cursor)
    {
        items = items.split_off(pos + 1);
    }

    let next_cursor = if items.len() > limit {
        Some(items[limit - 1].id.clone())
    } else {
        None
    };
    items.truncate(limit);

    Ok(Json(ListAgentsResponse { items, next_cursor }))
}

pub async fn get_agent(
    _auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<AgentDetail>, ApiError> {
    if let Some(rec) = state.agent_store.get(&id)? {
        return Ok(Json(rec.to_detail()));
    }
    if let Some(storage) = state.registry_storage().await {
        let lookup_id = id.clone();
        if let Ok(Ok(def)) = tokio::task::spawn_blocking(move || {
            agent_core::agent_registry::get(&storage, &lookup_id)
        })
        .await
        {
            return Ok(Json(AgentDetail {
                id: def.id,
                name: def.name,
                status: "ACTIVE".into(),
                created_at: def.created_at,
                updated_at: def.updated_at,
                latest_run_id: None,
                workspace: WorkspaceView {
                    workspace_type: "host".into(),
                    path: String::new(),
                },
                repos: Vec::new(),
                mode: Some(def.permission_mode),
            }));
        }
    }
    Err(ApiError::NotFound(format!("agent {id} not found")))
}

pub async fn archive_agent(
    _auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<crate::models::AgentDetail>, ApiError> {
    let rec = state.agent_store.update(&id, |r| {
        r.status = "ARCHIVED".into();
    })?;
    let sm = state.session_manager.clone();
    let sid = id.clone();
    let _ = tokio::task::spawn_blocking(move || sm.archive(&sid)).await;
    Ok(Json(rec.to_detail()))
}

pub async fn unarchive_agent(
    _auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<crate::models::AgentDetail>, ApiError> {
    let rec = state.agent_store.update(&id, |r| {
        r.status = "ACTIVE".into();
    })?;
    let sm = state.session_manager.clone();
    let sid = id.clone();
    let _ = tokio::task::spawn_blocking(move || sm.unarchive(&sid)).await;
    Ok(Json(rec.to_detail()))
}

pub async fn delete_agent(
    _auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // Cancel any live runs for this agent first.
    if let Some(rec) = state.agent_store.get(&id)? {
        for run_id in &rec.run_ids {
            let rm_arc = state.run_manager_for(run_id).await;
            let rm = rm_arc.lock().await;
            if let Ok(handle_state) = rm.run_state(run_id).await
                && handle_state.is_alive()
            {
                let _ = rm.cancel_run(run_id).await;
            }
            drop(rm);
            state.unregister_run_manager(run_id).await;
        }
    }

    let deleted = state.agent_store.delete(&id)?;
    if !deleted {
        return Err(ApiError::NotFound(format!("agent {id} not found")));
    }
    let sm = state.session_manager.clone();
    let sid = id.clone();
    let _ = tokio::task::spawn_blocking(move || sm.delete(&sid)).await;
    Ok(Json(serde_json::json!({ "id": id, "deleted": true })))
}

fn truncate_name(text: &str) -> String {
    let t = text.trim();
    if t.chars().count() <= 60 {
        t.to_string()
    } else {
        format!("{}…", t.chars().take(59).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AgentDetail, AgentSummary, CreateAgentResponse};
    use crate::store::AgentStore;
    use agent_core::agent_registry::{self, AgentDef};
    use agent_core::memory::storage::Storage;
    use agent_core::{AgentMode, Brain, Config, RunManager, SessionManager};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use std::path::PathBuf;
    use std::sync::Arc;
    use tower::ServiceExt;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let path = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_state(root: &std::path::Path) -> AppState {
        let mut config: Config = serde_json::from_value(serde_json::json!({
            "default_model": "test/default",
            "memory": {
                "mode": "stateless",
                "db_path": root.join("mem.db").to_string_lossy()
            },
            "providers": {
                "test": {
                    "name": "test",
                    "base_url": "http://127.0.0.1:1",
                    "api_key": "sk-test",
                    "models": {
                        "default": { "model_id": "mock-default" },
                        "a": { "model_id": "mock-a" },
                        "b": { "model_id": "mock-b" }
                    }
                }
            }
        }))
        .expect("config");
        config.rebuild_models();
        let brain = Brain::from_config(config).expect("brain");
        let storage = Storage::new(root.join("gateway.db").to_str().unwrap()).expect("storage");
        let session_manager = Arc::new(SessionManager::new(storage.clone()));
        let run_manager = RunManager::new(brain).with_session_manager(session_manager.clone());
        let agent_store = Arc::new(AgentStore::open(root.join("agents")).expect("agent store"));
        AppState::new(
            run_manager,
            session_manager,
            agent_store,
            "secret-key".into(),
            "test-key".into(),
            "http://127.0.0.1:8787".into(),
            Some(storage),
        )
    }

    #[tokio::test]
    async fn scoped_create_agent_requests_never_mutate_shared_brain_model_or_mode() {
        let tmp = TempDir::new("gw-isolation");
        let work_a = tmp.0.join("work_a");
        let work_b = tmp.0.join("work_b");
        std::fs::create_dir_all(&work_a).unwrap();
        std::fs::create_dir_all(&work_b).unwrap();

        let state = test_state(&tmp.0);
        let app = crate::router(state.clone());

        let req_a = Request::builder()
            .method("POST")
            .uri("/v1/agents")
            .header("Authorization", "Bearer secret-key")
            .header("Content-Type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "prompt": { "text": "task a" },
                    "model": { "id": "test/a" },
                    "mode": "ask",
                    "env": { "type": "host", "cwd": work_a.to_string_lossy() }
                })
                .to_string(),
            ))
            .unwrap();
        let req_b = Request::builder()
            .method("POST")
            .uri("/v1/agents")
            .header("Authorization", "Bearer secret-key")
            .header("Content-Type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "prompt": { "text": "task b" },
                    "model": { "id": "test/b" },
                    "mode": "plan",
                    "env": { "type": "host", "cwd": work_b.to_string_lossy() }
                })
                .to_string(),
            ))
            .unwrap();

        let (resp_a, resp_b) = tokio::join!(app.clone().oneshot(req_a), app.oneshot(req_b));
        let resp_a = resp_a.unwrap();
        let resp_b = resp_b.unwrap();
        assert_eq!(resp_a.status(), StatusCode::OK);
        assert_eq!(resp_b.status(), StatusCode::OK);

        let body_a = axum::body::to_bytes(resp_a.into_body(), usize::MAX)
            .await
            .unwrap();
        let body_b = axum::body::to_bytes(resp_b.into_body(), usize::MAX)
            .await
            .unwrap();
        let parsed_a: CreateAgentResponse = serde_json::from_slice(&body_a).unwrap();
        let parsed_b: CreateAgentResponse = serde_json::from_slice(&body_b).unwrap();

        // Shared RunManager Brain must retain initial defaults.
        {
            let rm = state.run_manager.lock().await;
            assert_eq!(rm.brain().current_model_name(), "test/default");
            assert_eq!(rm.brain().mode(), AgentMode::Build);
        }

        // Each created run must retain its own isolated model and mode.
        let rm_a = state.run_manager_for(&parsed_a.run.id).await;
        {
            let rm = rm_a.lock().await;
            assert_eq!(rm.brain().current_model_name(), "test/a");
            assert_eq!(rm.brain().mode(), AgentMode::Ask);
            let _ = rm.cancel_run(&parsed_a.run.id).await;
        }
        let rm_b = state.run_manager_for(&parsed_b.run.id).await;
        {
            let rm = rm_b.lock().await;
            assert_eq!(rm.brain().current_model_name(), "test/b");
            assert_eq!(rm.brain().mode(), AgentMode::Plan);
            let _ = rm.cancel_run(&parsed_b.run.id).await;
        }
    }

    #[tokio::test]
    async fn list_and_get_agents_align_with_core_agent_registry() {
        let tmp = TempDir::new("gw-registry");
        let state = test_state(&tmp.0);
        let storage = state.registry_storage().await.expect("storage");
        agent_registry::create(
            &storage,
            &AgentDef {
                id: "reg-reviewer".into(),
                name: "Registry Reviewer".into(),
                model: "test/a".into(),
                permission_mode: "ask".into(),
                ..AgentDef::default()
            },
        )
        .unwrap();

        let app = crate::router(state);
        let list_req = Request::builder()
            .method("GET")
            .uri("/v1/agents")
            .header("Authorization", "Bearer secret-key")
            .body(Body::empty())
            .unwrap();
        let list_resp = app.clone().oneshot(list_req).await.unwrap();
        assert_eq!(list_resp.status(), StatusCode::OK);
        let list_bytes = axum::body::to_bytes(list_resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let list: ListAgentsResponse = serde_json::from_slice(&list_bytes).unwrap();
        assert!(
            list.items
                .iter()
                .any(|item: &AgentSummary| item.id == "reg-reviewer"
                    && item.name == "Registry Reviewer"),
            "{list:?}"
        );

        let get_req = Request::builder()
            .method("GET")
            .uri("/v1/agents/reg-reviewer")
            .header("Authorization", "Bearer secret-key")
            .body(Body::empty())
            .unwrap();
        let get_resp = app.oneshot(get_req).await.unwrap();
        assert_eq!(get_resp.status(), StatusCode::OK);
        let get_bytes = axum::body::to_bytes(get_resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let detail: AgentDetail = serde_json::from_slice(&get_bytes).unwrap();
        assert_eq!(detail.id, "reg-reviewer");
        assert_eq!(detail.mode.as_deref(), Some("ask"));
    }
}
