use agent_core::{AgentMode, McpClientManager};
use tauri::State;

use crate::state::AppState;

#[tauri::command]
pub async fn get_config(state: State<'_, AppState>) -> Result<agent_core::config::Config, String> {
    let manager = state.run_manager.lock().await;
    Ok(manager.config().clone())
}

#[tauri::command]
pub async fn save_config(
    state: State<'_, AppState>,
    mut config: agent_core::config::Config,
) -> Result<(), String> {
    config.rebuild_models();
    let (mcp_changed, default_model_changed) = {
        let mut manager = state.run_manager.lock().await;
        let prev = manager.config();
        let mcp_changed = prev.mcp != config.mcp;
        let default_model_changed = prev.default_model != config.default_model;
        manager
            .update_config(config.clone())
            .map_err(|e| e.to_string())?;
        if default_model_changed && !config.default_model.is_empty() {
            let _ = manager.switch_model(&config.default_model);
        }
        *state.brain_snapshot.write() = manager.brain().clone();
        (mcp_changed, default_model_changed)
    };
    let _ = default_model_changed;

    // Only reconnect MCP servers when MCP configuration actually changed so
    // editing providers / switching models / toggling thinking stays instant.
    if mcp_changed {
        let mut mcp_mgr = state.mcp_manager.lock().await;
        let mut new_mgr = McpClientManager::from_config(&config.mcp);
        let errors = new_mgr.connect_all().await;
        for (name, errs) in &errors {
            for err in errs {
                eprintln!("[MCP] Server '{}' connection failed: {}", name, err);
            }
        }
        *state.mcp_tool_defs.write() = new_mgr.all_tools();
        *mcp_mgr = new_mgr;
    }

    config.save(&state.config_path).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn switch_model(state: State<'_, AppState>, name: String) -> Result<(), String> {
    let mut manager = state.run_manager.lock().await;
    manager.switch_model(&name).map_err(|e| e.to_string())?;
    *state.brain_snapshot.write() = manager.brain().clone();
    Ok(())
}

#[tauri::command]
pub fn list_provider_presets() -> Vec<agent_core::ProviderPresetInfo> {
    agent_core::all_provider_presets()
}

#[tauri::command]
pub async fn discover_provider_models(
    request: agent_core::DiscoverModelsRequest,
) -> Result<agent_core::DiscoverModelsResponse, String> {
    agent_core::discover_provider_models(request)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub async fn test_provider_connection(
    base_url: String,
    api_key: String,
    preset_id: Option<String>,
    api_mode: Option<agent_core::ApiMode>,
) -> agent_core::ConnectionTestResponse {
    agent_core::test_provider_connection(&base_url, &api_key, preset_id.as_deref(), api_mode).await
}

#[tauri::command]
pub async fn resolve_all_model_capabilities(
    state: State<'_, AppState>,
) -> Result<std::collections::HashMap<String, agent_core::ModelCapabilities>, String> {
    let config = {
        let manager = state.run_manager.lock().await;
        manager.config().clone()
    };
    let mut resolved = std::collections::HashMap::new();
    for (provider_key, provider) in &config.providers {
        for (model_key, entry) in &provider.models {
            let full_key = format!("{provider_key}/{model_key}");
            let caps = agent_core::resolve_effective_capabilities(
                &entry.model_id,
                Some(entry),
                provider.max_context_tokens,
            );
            resolved.insert(full_key, caps);
        }
    }
    Ok(resolved)
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    serde::Deserialize::deserialize(deserializer).map(Some)
}

#[derive(Debug, serde::Deserialize)]
pub(crate) struct ModelSettingsPatchInput {
    #[serde(default)]
    thinking_enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    reasoning_effort: Option<Option<String>>,
    #[serde(default)]
    max_context_tokens: Option<usize>,
    #[serde(default)]
    max_tokens: Option<u32>,
    #[serde(default)]
    supports_images: Option<bool>,
    #[serde(default)]
    supports_thinking: Option<bool>,
    #[serde(default)]
    effort_levels: Option<Vec<String>>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    api_mode: Option<agent_core::ApiMode>,
}

/// Lightweight atomic update for a single model entry (used by Chat Thinking
/// Level selector & Model Menu). Never triggers MCP reconnection.
#[tauri::command]
pub async fn patch_model_settings(
    state: State<'_, AppState>,
    model_key: String,
    patch: ModelSettingsPatchInput,
    also_switch: Option<bool>,
) -> Result<agent_core::config::Config, String> {
    let slash = model_key
        .find('/')
        .ok_or_else(|| format!("Invalid model key: '{model_key}'"))?;
    let provider_key = &model_key[..slash];
    let entry_key = &model_key[slash + 1..];

    let mut manager = state.run_manager.lock().await;
    let mut config = manager.config().clone();
    let provider = config
        .providers
        .get_mut(provider_key)
        .ok_or_else(|| format!("Provider '{provider_key}' not found"))?;
    let entry = provider
        .models
        .get_mut(entry_key)
        .ok_or_else(|| format!("Model '{model_key}' not found"))?;

    if let Some(thinking) = patch.thinking_enabled {
        entry.thinking_enabled = thinking;
    }
    if let Some(effort_opt) = patch.reasoning_effort {
        entry.reasoning_effort = effort_opt.and_then(|s| {
            let trimmed = s.trim().to_string();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("off") {
                None
            } else {
                Some(trimmed)
            }
        });
    }
    if let Some(ctx) = patch.max_context_tokens {
        entry.max_context_tokens = Some(ctx);
    }
    if let Some(out) = patch.max_tokens {
        entry.max_tokens = Some(out);
    }
    if let Some(vision) = patch.supports_images {
        entry.supports_images = Some(vision);
    }
    if let Some(sup_think) = patch.supports_thinking {
        entry.supports_thinking = Some(sup_think);
    }
    if let Some(levels) = patch.effort_levels {
        entry.effort_levels = if levels.is_empty() {
            None
        } else {
            Some(levels)
        };
    }
    if let Some(name) = patch.display_name {
        entry.display_name = if name.trim().is_empty() {
            None
        } else {
            Some(name)
        };
    }
    if let Some(mode) = patch.api_mode {
        entry.api_mode = Some(mode);
    }

    let should_switch = also_switch.unwrap_or(false) || config.default_model == model_key;
    if also_switch.unwrap_or(false) {
        config.default_model = model_key.clone();
    }

    config.rebuild_models();
    manager
        .update_config(config.clone())
        .map_err(|e| e.to_string())?;
    if should_switch {
        manager
            .switch_model(&model_key)
            .map_err(|e| e.to_string())?;
    }
    *state.brain_snapshot.write() = manager.brain().clone();
    drop(manager);

    config.save(&state.config_path).map_err(|e| e.to_string())?;
    Ok(config)
}

/// Fast-path permission preset update from Chat toolbar or Settings > Permissions.
/// Updates `config.permissions.mode` and `config.permissions.auto_allow_up_to`
/// in memory and on disk without triggering MCP reconnection.
#[tauri::command]
pub async fn set_permission_level(
    state: State<'_, AppState>,
    mode: String,
    auto_allow_up_to: Option<String>,
) -> Result<agent_core::config::Config, String> {
    let parsed_mode: agent_core::permission::PermissionMode =
        serde_json::from_value(serde_json::Value::String(mode.trim().to_ascii_lowercase()))
            .map_err(|_| format!("Invalid permission mode: '{mode}'"))?;
    let parsed_auto_allow: Option<agent_core::permission::DangerLevel> = match auto_allow_up_to {
        Some(raw) if !raw.trim().is_empty() => Some(
            serde_json::from_value(serde_json::Value::String(raw.trim().to_ascii_lowercase()))
                .map_err(|_| format!("Invalid auto_allow_up_to level: '{raw}'"))?,
        ),
        _ => None,
    };

    let mut manager = state.run_manager.lock().await;
    let mut config = manager.config().clone();
    config.permissions.mode = parsed_mode;
    config.permissions.auto_allow_up_to = parsed_auto_allow;

    manager
        .update_config(config.clone())
        .map_err(|e| e.to_string())?;
    *state.brain_snapshot.write() = manager.brain().clone();
    drop(manager);

    config.save(&state.config_path).map_err(|e| e.to_string())?;
    Ok(config)
}

#[tauri::command]
pub async fn get_permission_governance(
    state: State<'_, AppState>,
    session_id: Option<String>,
    workspace: Option<String>,
) -> Result<agent_core::PermissionGovernanceSnapshot, String> {
    let live = {
        let manager = state.run_manager.lock().await;
        manager.live_permissions()
    };
    let ws_path = workspace
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from);
    Ok(live.governance_snapshot(session_id.as_deref(), ws_path.as_deref(), 50))
}

#[tauri::command]
pub async fn update_permission_settings(
    state: State<'_, AppState>,
    sandbox_mode: Option<String>,
    scrub_sensitive_env: Option<bool>,
    sandbox_paths: Option<Vec<String>>,
    protected_paths: Option<Vec<String>>,
) -> Result<agent_core::config::Config, String> {
    let parsed_sandbox: Option<agent_core::OsSandboxMode> = match sandbox_mode {
        Some(raw) if !raw.trim().is_empty() => Some(
            serde_json::from_value(serde_json::Value::String(raw.trim().to_ascii_lowercase()))
                .map_err(|_| format!("Invalid sandbox_mode: '{raw}'"))?,
        ),
        _ => None,
    };

    let mut manager = state.run_manager.lock().await;
    let mut config = manager.config().clone();
    if let Some(sm) = parsed_sandbox {
        config.permissions.sandbox_mode = sm;
    }
    if let Some(scrub) = scrub_sensitive_env {
        config.permissions.scrub_sensitive_env = scrub;
    }
    if let Some(paths) = sandbox_paths {
        config.permissions.sandbox_paths = paths
            .into_iter()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
    }
    if let Some(paths) = protected_paths {
        config.permissions.protected_paths = paths
            .into_iter()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
    }

    manager
        .update_config(config.clone())
        .map_err(|e| e.to_string())?;
    *state.brain_snapshot.write() = manager.brain().clone();
    drop(manager);

    config.save(&state.config_path).map_err(|e| e.to_string())?;
    Ok(config)
}

#[tauri::command]
pub async fn remove_permission_whitelist(
    state: State<'_, AppState>,
    scope: String,
    pattern: agent_core::ToolPermissionPattern,
    session_id: Option<String>,
    workspace: Option<String>,
) -> Result<agent_core::PermissionGovernanceSnapshot, String> {
    let live = {
        let manager = state.run_manager.lock().await;
        manager.live_permissions()
    };
    let ws_path = workspace
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from);
    let parsed_scope = match scope.trim().to_ascii_lowercase().as_str() {
        "session" => agent_core::ApprovalScope::Session,
        "project" => agent_core::ApprovalScope::Project,
        "global" | "persistent" => agent_core::ApprovalScope::Persistent,
        other => return Err(format!("Invalid whitelist scope: '{other}'")),
    };
    live.remove_whitelist_entry(
        &parsed_scope,
        &pattern,
        session_id.as_deref(),
        ws_path.as_deref(),
    )
    .map_err(|e| e.to_string())?;
    if scope.eq_ignore_ascii_case("global") || scope.eq_ignore_ascii_case("persistent") {
        let mut manager = state.run_manager.lock().await;
        let mut config = manager.config().clone();
        config.permissions = live.config_snapshot();
        let _ = manager.update_config(config.clone());
        *state.brain_snapshot.write() = manager.brain().clone();
    }
    Ok(live.governance_snapshot(session_id.as_deref(), ws_path.as_deref(), 50))
}

#[tauri::command]
pub async fn add_permission_blacklist(
    state: State<'_, AppState>,
    pattern: agent_core::ToolPermissionPattern,
    session_id: Option<String>,
    workspace: Option<String>,
) -> Result<agent_core::PermissionGovernanceSnapshot, String> {
    let live = {
        let manager = state.run_manager.lock().await;
        manager.live_permissions()
    };
    let ws_path = workspace
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from);
    live.record_persistent_deny(session_id.as_deref(), pattern)
        .map_err(|e| e.to_string())?;
    {
        let mut manager = state.run_manager.lock().await;
        let mut config = manager.config().clone();
        config.permissions = live.config_snapshot();
        let _ = manager.update_config(config);
        *state.brain_snapshot.write() = manager.brain().clone();
    }
    Ok(live.governance_snapshot(session_id.as_deref(), ws_path.as_deref(), 50))
}

#[tauri::command]
pub async fn remove_permission_blacklist(
    state: State<'_, AppState>,
    pattern: agent_core::ToolPermissionPattern,
    session_id: Option<String>,
    workspace: Option<String>,
) -> Result<agent_core::PermissionGovernanceSnapshot, String> {
    let live = {
        let manager = state.run_manager.lock().await;
        manager.live_permissions()
    };
    let ws_path = workspace
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from);
    live.remove_blacklist_entry(&pattern)
        .map_err(|e| e.to_string())?;
    {
        let mut manager = state.run_manager.lock().await;
        let mut config = manager.config().clone();
        config.permissions = live.config_snapshot();
        let _ = manager.update_config(config);
        *state.brain_snapshot.write() = manager.brain().clone();
    }
    Ok(live.governance_snapshot(session_id.as_deref(), ws_path.as_deref(), 50))
}

#[tauri::command]
pub async fn clear_session_permissions(
    state: State<'_, AppState>,
    session_id: String,
    workspace: Option<String>,
) -> Result<agent_core::PermissionGovernanceSnapshot, String> {
    let live = {
        let manager = state.run_manager.lock().await;
        manager.live_permissions()
    };
    let ws_path = workspace
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from);
    live.clear_session_approvals(Some(&session_id));
    Ok(live.governance_snapshot(Some(&session_id), ws_path.as_deref(), 50))
}

#[tauri::command]
pub async fn set_mode(state: State<'_, AppState>, mode: String) -> Result<(), String> {
    let agent_mode = match mode.as_str() {
        "ask" => AgentMode::Ask,
        "plan" => AgentMode::Plan,
        "build" => AgentMode::Build,
        other => return Err(format!("unknown mode: {other}")),
    };
    let manager = state.run_manager.lock().await;
    manager.set_mode(agent_mode);
    Ok(())
}

#[tauri::command]
pub async fn get_mode(state: State<'_, AppState>) -> Result<String, String> {
    let manager = state.run_manager.lock().await;
    let mode_str = match manager.mode() {
        AgentMode::Ask => "ask",
        AgentMode::Plan => "plan",
        AgentMode::Build => "build",
    };
    Ok(mode_str.to_string())
}

// ── Session commands ─────────────────────────────────────────────────
