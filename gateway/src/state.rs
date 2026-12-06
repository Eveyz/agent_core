//! Shared application state.

use crate::error::ApiError;
use crate::store::AgentStore;
use agent_core::memory::storage::Storage;
use agent_core::{AgentMode, RunManager, SessionManager};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};

#[derive(Clone)]
pub struct AppState {
    pub run_manager: Arc<Mutex<RunManager>>,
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
        Self {
            run_manager: Arc::new(Mutex::new(run_manager)),
            session_manager,
            agent_store,
            api_key,
            api_key_name,
            public_base_url,
            storage,
            run_managers: Arc::new(RwLock::new(HashMap::new())),
        }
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
