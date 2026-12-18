use tauri::State;

use crate::state::AppState;

#[tauri::command]
pub async fn get_agverse_md() -> Result<String, String> {
    let path = agent_core::paths::get_global_agverse_md_path();
    std::fs::read_to_string(&path).map_err(|e| format!("Failed to read agverse.md: {e}"))
}

#[tauri::command]
pub async fn clear_agverse_pending_notes() -> Result<usize, String> {
    let path = agent_core::paths::get_global_agverse_md_path();
    tokio::task::spawn_blocking(move || {
        agent_core::memory::agverse_md::clear_pending_notes_file(&path).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("clear pending task failed: {e}"))?
}

#[tauri::command]
pub async fn promote_agverse_pending_notes() -> Result<usize, String> {
    let path = agent_core::paths::get_global_agverse_md_path();
    tokio::task::spawn_blocking(move || {
        agent_core::memory::agverse_md::promote_pending_notes_file(&path).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("promote pending task failed: {e}"))?
}

#[tauri::command]
pub async fn maintain_agverse_md() -> Result<agent_core::memory::agverse_md::MaintainReport, String>
{
    let path = agent_core::paths::get_global_agverse_md_path();
    tokio::task::spawn_blocking(move || {
        agent_core::memory::agverse_md::maintain_agverse_file(&path).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("maintain agverse task failed: {e}"))?
}

#[tauri::command]
pub async fn reorganize_agverse_md(
    state: State<'_, AppState>,
) -> Result<agent_core::memory::reflection::ReorganizeReport, String> {
    let model_config = {
        let manager = state.run_manager.lock().await;
        let config = manager.config();
        let preferred = manager
            .reflection_effective_model()
            .and_then(|key| config.get_model(key).cloned());
        preferred
            .or_else(|| config.default_model().ok().cloned())
            .ok_or_else(|| "No model configured for AI Reorganize.".to_string())?
    };
    let client = agent_core::client::OpenAIClient::new(model_config);
    let path = agent_core::paths::get_global_agverse_md_path();
    let storage = state.storage.clone();
    agent_core::memory::reflection::reorganize_agverse_md(&client, storage, &path)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn restore_previous_agverse_md() -> Result<String, String> {
    let path = agent_core::paths::get_global_agverse_md_path();
    tokio::task::spawn_blocking(move || {
        agent_core::memory::agverse_md::restore_agverse_backup(&path).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("restore agverse backup task failed: {e}"))?
}

#[tauri::command]
pub async fn has_agverse_md_backup() -> Result<bool, String> {
    let path = agent_core::paths::get_global_agverse_md_path();
    Ok(agent_core::memory::agverse_md::has_agverse_backup(&path))
}

#[tauri::command]
pub async fn get_reflection_status(
    state: State<'_, AppState>,
) -> Result<agent_core::memory::reflection::ReflectionStatus, String> {
    let storage = state.storage.clone();
    let mut status = tokio::task::spawn_blocking(move || {
        agent_core::memory::reflection::reflection_status(storage)
    })
    .await
    .map_err(|e| format!("reflection status task failed: {e}"))?
    .map_err(|e| e.to_string())?;
    let manager = state.run_manager.lock().await;
    status.enabled = manager.has_reflection_daemon();
    status.configured_enabled = manager.reflection_configured_enabled();
    status.effective_model = manager
        .reflection_effective_model()
        .unwrap_or_default()
        .to_string();
    status.config_error = manager
        .reflection_config_error()
        .unwrap_or_default()
        .to_string();
    Ok(status)
}

#[tauri::command]
pub async fn trigger_reflection_now(
    state: State<'_, AppState>,
    max_batches: Option<usize>,
) -> Result<agent_core::memory::reflection::FlushReport, String> {
    let daemon = {
        let manager = state.run_manager.lock().await;
        if let Some(err) = manager.reflection_config_error() {
            return Err(err.to_string());
        }
        manager.reflection_daemon()
    };
    let Some(daemon) = daemon else {
        return Err("Background reflection is currently disabled.".to_string());
    };
    daemon
        .flush_now(max_batches.unwrap_or(5))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn skip_reflection_backlog(state: State<'_, AppState>) -> Result<usize, String> {
    let storage = state.storage.clone();
    tokio::task::spawn_blocking(move || {
        agent_core::memory::reflection::skip_reflection_backlog(storage).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("skip backlog task failed: {e}"))?
}

#[tauri::command]
pub async fn get_memory_changes(
    state: State<'_, AppState>,
    limit: Option<usize>,
) -> Result<Vec<agent_core::memory::reflection::MemoryChangeEntry>, String> {
    let storage = state.storage.clone();
    let cap = limit.unwrap_or(30);
    tokio::task::spawn_blocking(move || {
        agent_core::memory::reflection::list_memory_changes(storage, cap).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("memory changes task failed: {e}"))?
}

#[tauri::command]
pub async fn undo_memory_change(
    state: State<'_, AppState>,
    change_id: String,
) -> Result<bool, String> {
    let storage = state.storage.clone();
    tokio::task::spawn_blocking(move || {
        agent_core::memory::reflection::undo_memory_change(storage, &change_id)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("undo memory change task failed: {e}"))?
}

#[tauri::command]
pub async fn resolve_pinned_conflict(
    state: State<'_, AppState>,
    change_id: String,
    apply_new: bool,
) -> Result<bool, String> {
    let storage = state.storage.clone();
    tokio::task::spawn_blocking(move || {
        agent_core::memory::reflection::resolve_pinned_conflict(storage, &change_id, apply_new)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("resolve pinned conflict task failed: {e}"))?
}

#[tauri::command]
pub async fn list_durable_facts(
    state: State<'_, AppState>,
    limit: Option<usize>,
) -> Result<Vec<agent_core::memory::reflection::DurableFactEntry>, String> {
    let storage = state.storage.clone();
    let cap = limit.unwrap_or(100);
    tokio::task::spawn_blocking(move || {
        agent_core::memory::reflection::list_durable_facts(storage, cap).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("list durable facts task failed: {e}"))?
}

#[tauri::command]
pub async fn toggle_fact_pin(
    state: State<'_, AppState>,
    fact_id: String,
    pinned: bool,
) -> Result<bool, String> {
    let storage = state.storage.clone();
    tokio::task::spawn_blocking(move || {
        agent_core::memory::reflection::set_fact_pinned(storage, &fact_id, pinned)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("toggle fact pin task failed: {e}"))?
}
