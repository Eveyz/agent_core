use parking_lot::Mutex;
use std::time::Instant;
use tauri::State;

use crate::state::AppState;

// ── Skills cache ───────────────────────────────────────────────────────

static SKILL_CACHE: std::sync::LazyLock<
    Mutex<
        std::collections::HashMap<
            String,
            (Instant, Vec<agent_core::skills::manifest::SkillManifest>),
        >,
    >,
> = std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));
const SKILL_CACHE_TTL: u64 = 30; // seconds

fn skill_cache_is_fresh(scope_key: &str) -> bool {
    SKILL_CACHE
        .lock()
        .get(scope_key)
        .is_some_and(|(cached_at, _)| cached_at.elapsed().as_secs() < SKILL_CACHE_TTL)
}

#[tauri::command]
pub async fn get_skills(
    state: State<'_, AppState>,
    session_id: Option<String>,
    workspace: Option<String>,
    force: Option<bool>,
) -> Result<Vec<agent_core::skills::manifest::SkillManifest>, String> {
    let force = force.unwrap_or(false);
    let workspace = if let Some(session_id) = session_id {
        let session_manager = state.session_manager.clone();
        tokio::task::spawn_blocking(move || session_manager.get_meta(&session_id))
            .await
            .map_err(|e| format!("session meta lookup task failed: {e}"))?
            .map_err(|e| format!("failed to resolve skill workspace: {e}"))?
            .map(|meta| std::path::PathBuf::from(meta.cwd))
    } else if let Some(workspace) = workspace.filter(|value| !value.trim().is_empty()) {
        Some(std::path::PathBuf::from(workspace))
    } else {
        None
    };
    let scope_key = workspace
        .as_deref()
        .and_then(|path| path.canonicalize().ok())
        .or_else(|| workspace.clone())
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| "__global__".to_string());

    // Prefer the exact workspace manager used by Runs so UI listing and runtime
    // activation share one source of truth. Rescan when forced or TTL expired —
    // otherwise newly added SKILL.md files stay invisible until process restart.
    {
        let run_manager = state.run_manager.lock().await;
        if let Some(sm) = run_manager
            .brain()
            .skill_manager_for_workspace(workspace.as_deref())
            .map_err(|e| e.to_string())?
        {
            let mut mgr = sm.lock();
            if force || !skill_cache_is_fresh(&scope_key) {
                let _ = mgr.reload_preserving_active().map_err(|e| e.to_string())?;
            }
            let skills: Vec<_> = mgr.list().into_iter().cloned().collect();
            SKILL_CACHE
                .lock()
                .insert(scope_key, (Instant::now(), skills.clone()));
            return Ok(skills);
        }
    }

    // Fallback: independent scan (Brain has no skill_manager).
    if !force {
        if let Some((cached_at, cached)) = SKILL_CACHE.lock().get(&scope_key) {
            if cached_at.elapsed().as_secs() < SKILL_CACHE_TTL {
                return Ok(cached.clone());
            }
        }
    }
    let mut manager = if workspace.is_some() {
        agent_core::skills::SkillManager::with_global_defaults()
    } else {
        agent_core::skills::SkillManager::with_defaults()
    };
    if let Some(workspace) = workspace.as_deref() {
        manager.add_workspace_root(workspace);
    }
    manager.scan().map_err(|e| e.to_string())?;
    let skills: Vec<agent_core::skills::manifest::SkillManifest> =
        manager.list().into_iter().cloned().collect();
    SKILL_CACHE
        .lock()
        .insert(scope_key, (Instant::now(), skills.clone()));
    Ok(skills)
}

#[tauri::command]
pub async fn invalidate_skills_cache(state: State<'_, AppState>) -> Result<(), String> {
    SKILL_CACHE.lock().clear();
    // Rescan global + every cached workspace manager so newly installed skills
    // are activatable everywhere without waiting for a new process.
    let run_manager = state.run_manager.lock().await;
    let _ = run_manager
        .brain()
        .reload_all_skill_managers()
        .map_err(|e| e.to_string())?;
    Ok(())
}

// ── Cronjob / Scheduled Tasks commands ─────────────────────────────────

/// Resolve the skill drafts directory (~/.agverse/skill_drafts/).
fn skill_drafts_dir() -> std::path::PathBuf {
    agent_core::paths::get_agverse_dir().join("skill_drafts")
}

/// Resolve the user skills directory (~/.agverse/skills/).
fn user_skills_dir() -> std::path::PathBuf {
    agent_core::paths::get_agverse_dir().join("skills")
}

#[tauri::command]
pub async fn generate_agent_skill_drafts(
    state: State<'_, AppState>,
    agent_id: String,
    limit: Option<usize>,
) -> Result<agent_core::agent_registry::DraftGenerationResult, String> {
    let storage = state.storage.clone();
    let drafts_dir = skill_drafts_dir();
    let limit = limit.unwrap_or(100);
    tokio::task::spawn_blocking(move || {
        agent_core::agent_registry::generate_drafts(&storage, &agent_id, &drafts_dir, limit)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("generate_agent_skill_drafts task failed: {e}"))?
}

#[tauri::command]
pub async fn list_skill_drafts() -> Result<Vec<agent_core::agent_registry::SkillDraft>, String> {
    let drafts_dir = skill_drafts_dir();
    tokio::task::spawn_blocking(move || {
        agent_core::agent_registry::list_drafts(&drafts_dir).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("list_skill_drafts task failed: {e}"))?
}

#[tauri::command]
pub async fn approve_skill_draft(state: State<'_, AppState>, name: String) -> Result<(), String> {
    let drafts_dir = skill_drafts_dir();
    let skills_dir = user_skills_dir();
    tokio::task::spawn_blocking(move || {
        agent_core::agent_registry::approve_draft(&drafts_dir, &skills_dir, &name)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("approve_skill_draft task failed: {e}"))??;
    // Keep UI + Brain in sync after promoting a draft.
    invalidate_skills_cache(state).await
}

#[tauri::command]
pub async fn reject_skill_draft(name: String) -> Result<(), String> {
    let drafts_dir = skill_drafts_dir();
    tokio::task::spawn_blocking(move || {
        agent_core::agent_registry::reject_draft(&drafts_dir, &name).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("reject_skill_draft task failed: {e}"))?
}

// ── App entry point ──────────────────────────────────────────────────
