//! Multi-agent Channel REST API (`/v1/channels/*`) powered by `agent_core::ChannelRoom`
//! and `agent_core::ChannelDriver` — bringing Grok-Bots channel collaboration to the remote gateway.

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::state::AppState;
use agent_core::{
    ChannelCommand, ChannelListPage, ChannelWorkspaceMode, CommandOutcome, ListScope, RoomBoard,
    RoomSnapshot,
};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
pub struct ListChannelsQuery {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct CreateChannelRequest {
    #[serde(default)]
    pub title: String,
    pub agent_ids: Vec<String>,
    #[serde(default)]
    pub lead_agent_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PostChannelMessageRequest {
    pub text: String,
    #[serde(default)]
    pub mentions: Vec<String>,
    #[serde(default)]
    pub ask_everyone: Option<bool>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct StopChannelRunRequest {
    #[serde(default)]
    pub run_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct WorkspaceModeRequest {
    pub mode: String,
}

#[derive(Debug, Serialize)]
pub struct WorkspaceModeResponse {
    pub channel_id: String,
    pub mode: String,
}

pub async fn list_channels(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(query): Query<ListChannelsQuery>,
) -> Result<Json<ChannelListPage>, ApiError> {
    let room = state.channel_room().await?;
    let project_id = query
        .project_id
        .unwrap_or_else(|| "__adhoc_chat__".to_string());
    let limit = query.limit;
    let page = tokio::task::spawn_blocking(move || {
        room.list(ListScope {
            project_id,
            after_updated_at: None,
            limit,
        })
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(Json(page))
}

pub async fn create_channel(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<CreateChannelRequest>,
) -> Result<(StatusCode, Json<CommandOutcome>), ApiError> {
    if req.agent_ids.is_empty() {
        return Err(ApiError::BadRequest(
            "agent_ids must contain at least one agent".into(),
        ));
    }
    let room = state.channel_room().await?;
    let outcome = tokio::task::spawn_blocking(move || {
        room.command(ChannelCommand::CreateChannel {
            title: req.title,
            agent_ids: req.agent_ids,
            lead_agent_id: req.lead_agent_id.unwrap_or_default(),
            project_id: Some(
                req.project_id
                    .unwrap_or_else(|| "__adhoc_chat__".to_string()),
            ),
            idempotency_key: req
                .idempotency_key
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        })
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    Ok((StatusCode::CREATED, Json(outcome)))
}

pub async fn get_channel(
    _auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<RoomSnapshot>, ApiError> {
    let room = state.channel_room().await?;
    let snapshot = tokio::task::spawn_blocking(move || room.snapshot(&id))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .map_err(|e| ApiError::NotFound(e.to_string()))?;
    Ok(Json(snapshot))
}

pub async fn post_message(
    _auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<PostChannelMessageRequest>,
) -> Result<(StatusCode, Json<CommandOutcome>), ApiError> {
    if req.text.trim().is_empty() {
        return Err(ApiError::BadRequest("text must not be empty".into()));
    }
    let room = state.channel_room().await?;
    let outcome = tokio::task::spawn_blocking(move || {
        room.command(ChannelCommand::PostMessage {
            channel_id: id,
            text: req.text,
            mentions: req.mentions,
            idempotency_key: req
                .idempotency_key
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            ask_everyone: req.ask_everyone,
        })
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    Ok((StatusCode::ACCEPTED, Json(outcome)))
}

pub async fn stop_run(
    _auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
    req: Option<Json<StopChannelRunRequest>>,
) -> Result<Json<CommandOutcome>, ApiError> {
    let room = state.channel_room().await?;
    let run_id = req.and_then(|Json(body)| body.run_id);
    let outcome = tokio::task::spawn_blocking(move || {
        room.command(ChannelCommand::StopRun {
            channel_id: id,
            run_id,
        })
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    Ok(Json(outcome))
}

pub async fn get_room_board(
    _auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<RoomBoard>, ApiError> {
    let room = state.channel_room().await?;
    let board = tokio::task::spawn_blocking(move || room.store().load_room_board(&id))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .map_err(|e| ApiError::NotFound(e.to_string()))?;
    Ok(Json(board))
}

pub async fn set_workspace_mode(
    _auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<WorkspaceModeRequest>,
) -> Result<Json<WorkspaceModeResponse>, ApiError> {
    let mode = ChannelWorkspaceMode::parse(&req.mode);
    let room = state.channel_room().await?;
    let channel_id = id.clone();
    tokio::task::spawn_blocking(move || room.store().set_workspace_mode(&channel_id, mode))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    Ok(Json(WorkspaceModeResponse {
        channel_id: id,
        mode: mode.as_str().to_string(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentStore, router};
    use agent_core::agent_registry::AgentDef;
    use agent_core::memory::storage::Storage;
    use agent_core::{Brain, Config, RunManager, SessionManager};
    use axum::body::Body;
    use axum::http::{Method, Request};
    use std::sync::Arc;
    use tower::ServiceExt;

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new(prefix: &str) -> Self {
            let p = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_state() -> (TempDir, AppState) {
        let dir = TempDir::new("gw-channels");
        let db_path = dir.0.join("gateway.db");
        let storage = Storage::new(db_path.to_str().unwrap()).unwrap();
        for (id, name, tools) in [
            ("coder", "Coder", vec!["read_file".to_string(), "edit".to_string()]),
            ("reviewer", "Reviewer", vec!["read_file".to_string(), "grep".to_string()]),
        ] {
            agent_core::agent_registry::create(
                &storage,
                &AgentDef {
                    id: id.into(),
                    name: name.into(),
                    tools,
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let mut config: Config = serde_json::from_value(serde_json::json!({
            "default_model": "test/mock",
            "memory": {
                "mode": "stateless",
                "embedding_enabled": false
            },
            "providers": {
                "test": {
                    "name": "test",
                    "base_url": "http://127.0.0.1:9",
                    "api_key": "test",
                    "models": {
                        "mock": { "model_id": "mock" }
                    }
                }
            }
        }))
        .unwrap();
        config.rebuild_models();
        let brain = Brain::from_config(config).unwrap();
        let session_manager = Arc::new(SessionManager::new(storage.clone()));
        let run_manager = RunManager::new(brain).with_session_manager(session_manager.clone());
        let agent_store = Arc::new(AgentStore::open(dir.0.join("agents")).unwrap());
        let state = AppState::new(
            run_manager,
            session_manager,
            agent_store,
            "secret-key".into(),
            "test-key".into(),
            "http://127.0.0.1:8787".into(),
            Some(storage),
        );
        (dir, state)
    }

    async fn json_body(resp: axum::response::Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn gateway_channel_crud_board_and_workspace_mode_roundtrip() {
        let (_dir, state) = test_state();
        let app = router(state.clone());

        // 1. Create channel
        let create_req = Request::builder()
            .method(Method::POST)
            .uri("/v1/channels")
            .header("authorization", "Bearer secret-key")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "title": "Eng Team",
                    "agent_ids": ["coder", "reviewer"],
                    "lead_agent_id": "coder"
                })
                .to_string(),
            ))
            .unwrap();
        let resp = app.clone().oneshot(create_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let created = json_body(resp).await;
        let channel_id = created["channel_id"].as_str().unwrap().to_string();

        // 2. List channels
        let list_req = Request::builder()
            .method(Method::GET)
            .uri("/v1/channels")
            .header("authorization", "Bearer secret-key")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(list_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let list = json_body(resp).await;
        assert_eq!(list["items"].as_array().unwrap().len(), 1);
        assert_eq!(list["items"][0]["title"], "Eng Team");

        // 3. Snapshot channel
        let get_req = Request::builder()
            .method(Method::GET)
            .uri(format!("/v1/channels/{channel_id}"))
            .header("authorization", "Bearer secret-key")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(get_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let snap = json_body(resp).await;
        assert_eq!(snap["channel"]["id"], channel_id);
        assert_eq!(snap["channel"]["members"].as_array().unwrap().len(), 2);

        // 4. Switch workspace mode to project
        let ws_req = Request::builder()
            .method(Method::PUT)
            .uri(format!("/v1/channels/{channel_id}/workspace-mode"))
            .header("authorization", "Bearer secret-key")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"mode":"project"}"#))
            .unwrap();
        let resp = app.clone().oneshot(ws_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let ws = json_body(resp).await;
        assert_eq!(ws["mode"], "project");

        // 5. Read shared Room Board
        let board_req = Request::builder()
            .method(Method::GET)
            .uri(format!("/v1/channels/{channel_id}/board"))
            .header("authorization", "Bearer secret-key")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(board_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let board = json_body(resp).await;
        assert_eq!(board["goal"], "");
    }
}
