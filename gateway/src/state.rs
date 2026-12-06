//! Shared application state.

use crate::error::ApiError;
use crate::store::AgentStore;
use agent_core::memory::storage::Storage;
use agent_core::{
    ActiveAgentRuns, AgentMode, Brain, ChannelDriver, ChannelRoom, ModelIntentClassifier,
    NoopChannelEventSink, RoomExecutor, RunManager, SessionManager, WorkspaceLeaseManager,
    coordinator_model_key,
};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, OnceCell, RwLock};

struct GatewayChannelExecutor {
    storage: Storage,
    brain_snapshot: Arc<parking_lot::RwLock<Arc<Brain>>>,
    session_manager: Arc<SessionManager>,
    active_agent_runs: ActiveAgentRuns,
    workspace_leases: WorkspaceLeaseManager,
}

impl RoomExecutor for GatewayChannelExecutor {
    fn schedule(&self, room: ChannelRoom, run_id: String) {
        let storage = self.storage.clone();
        let brain_snapshot = self.brain_snapshot.clone();
        let session_manager = self.session_manager.clone();
        let active_agent_runs = self.active_agent_runs.clone();
        let workspace_leases = self.workspace_leases.clone();
        tokio::spawn(async move {
            let driver = ChannelDriver::new(
                storage,
                Arc::new(move || brain_snapshot.read().clone()),
                session_manager,
                active_agent_runs,
                workspace_leases,
                Arc::new(NoopChannelEventSink),
            );
            if let Err(error) = driver.drive_run(room, run_id).await {
                tracing::warn!("gateway channel run failed: {error:#}");
            }
        });
    }
}

#[derive(Clone)]
pub struct AppState {
    pub run_manager: Arc<Mutex<RunManager>>,
    pub brain_snapshot: Arc<parking_lot::RwLock<Arc<Brain>>>,
    pub session_manager: Arc<SessionManager>,
    pub agent_store: Arc<AgentStore>,
    pub api_key: String,
    pub api_key_name: String,
    /// Base URL used for artifact download links (e.g. http://127.0.0.1:8787).
    pub public_base_url: String,
    /// Optional SQLite storage handle shared with core::agent_registry.
    pub storage: Option<Storage>,
    /// Per-run isolated RunManagers so concurrent HTTP handlers never mutate
    /// global model/mode state on `run_manager`.
    pub run_managers: Arc<RwLock<HashMap<String, Arc<Mutex<RunManager>>>>>,
    pub active_agent_runs: ActiveAgentRuns,
    pub channel_workspace_leases: WorkspaceLeaseManager,
    channel_room: Arc<OnceCell<ChannelRoom>>,
}

impl AppState {
    pub fn new(
        run_manager: RunManager,
        session_manager: Arc<SessionManager>,
        agent_store: Arc<AgentStore>,
        api_key: String,
        api_key_name: String,
        public_base_url: String,
        storage: Option<Storage>,
    ) -> Self {
        let brain_snapshot = Arc::new(parking_lot::RwLock::new(run_manager.brain().clone()));
        Self {
            run_manager: Arc::new(Mutex::new(run_manager)),
            brain_snapshot,
            session_manager,
            agent_store,
            api_key,
            api_key_name,
            public_base_url,
            storage,
            run_managers: Arc::new(RwLock::new(HashMap::new())),
            active_agent_runs: ActiveAgentRuns::default(),
            channel_workspace_leases: WorkspaceLeaseManager::new(),
            channel_room: Arc::new(OnceCell::new()),
        }
    }

    /// Lazily construct the shared `ChannelRoom` backed by `ChannelDriver` so
    /// the remote HTTP gateway shares the exact same multi-agent engine as Desktop.
    pub async fn channel_room(&self) -> Result<ChannelRoom, ApiError> {
        let storage = self
            .registry_storage()
            .await
            .ok_or_else(|| ApiError::Internal("channel storage unavailable".into()))?;
        let room = self
            .channel_room
            .get_or_init(|| async {
                let executor = Arc::new(GatewayChannelExecutor {
                    storage: storage.clone(),
                    brain_snapshot: self.brain_snapshot.clone(),
                    session_manager: self.session_manager.clone(),
                    active_agent_runs: self.active_agent_runs.clone(),
                    workspace_leases: self.channel_workspace_leases.clone(),
                });
                let brain_for_coord = self.brain_snapshot.clone();
                let room = ChannelRoom::new(storage, executor).with_intent_classifier(Arc::new(
                    ModelIntentClassifier::new(move |input| {
                        let brain = brain_for_coord.read().clone();
                        let config = brain.config();
                        let model = if let Some(key) =
                            coordinator_model_key(input, config.coordinator_model.as_deref())
                        {
                            config
                                .get_model(&key)
                                .cloned()
                                .or_else(|| config.default_model().ok().cloned())
                        } else {
                            config.default_model().ok().cloned()
                        }
                        .ok_or_else(|| anyhow::anyhow!("no model configured for coordinator"))?;
                        let mut client = agent_core::client::OpenAIClient::new(model);
                        client.set_temperature(0.0);
                        client.set_max_tokens(256);
                        Ok(client)
                    }),
                ));
                let _ = room.recover_interrupted();
                room
            })
            .await;
        Ok(room.clone())
    }

    /// Resolve SQLite storage for agent registry lookups, falling back to the
    /// base Brain's memory storage when explicit `storage` wasn't provided.
    pub async fn registry_storage(&self) -> Option<Storage> {
        if let Some(ref storage) = self.storage {
            return Some(storage.clone());
        }
        let rm = self.run_manager.lock().await;
        rm.brain()
            .memory()
            .map(|mm| mm.lock().storage())
    }

    /// Build an isolated request-scoped RunManager cloned from the shared Brain
    /// without mutating the shared Brain or RunManager.
    pub async fn scoped_run_manager(
        &self,
        model: Option<&str>,
        mode: Option<AgentMode>,
    ) -> Result<Arc<Mutex<RunManager>>, ApiError> {
        let base_brain = {
            let rm = self.run_manager.lock().await;
            rm.brain().as_ref().clone()
        };
        let scoped_brain = base_brain
            .clone_with_overrides(model, mode)
            .map_err(|e| ApiError::BadRequest(format!("invalid model: {e}")))?;
        let rm = RunManager::new(scoped_brain).with_session_manager(self.session_manager.clone());
        Ok(Arc::new(Mutex::new(rm)))
    }

    pub async fn register_run_manager(&self, run_id: &str, rm: Arc<Mutex<RunManager>>) {
        self.run_managers
            .write()
            .await
            .insert(run_id.to_string(), rm);
    }

    pub async fn unregister_run_manager(&self, run_id: &str) {
        self.run_managers.write().await.remove(run_id);
    }

    pub async fn run_manager_for(&self, run_id: &str) -> Arc<Mutex<RunManager>> {
        if let Some(rm) = self.run_managers.read().await.get(run_id).cloned() {
            return rm;
        }
        self.run_manager.clone()
    }
}
