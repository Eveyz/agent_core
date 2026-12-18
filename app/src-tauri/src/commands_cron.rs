use tauri::State;

use crate::cron_executor;
use crate::state::AppState;

#[tauri::command]
pub async fn list_cronjobs(state: State<'_, AppState>) -> Result<Vec<agent_core::CronJob>, String> {
    Ok(state.cron_engine.list_jobs())
}

#[tauri::command]
pub async fn get_cron_dashboard(
    state: State<'_, AppState>,
) -> Result<agent_core::CronDashboardSnapshot, String> {
    Ok(state.cron_engine.dashboard_snapshot())
}

#[tauri::command]
pub async fn preview_cron_schedule(
    cadence_type: String,
    cadence_value: String,
    timezone: Option<String>,
    count: Option<usize>,
) -> Result<agent_core::SchedulePreview, String> {
    let tz = timezone.as_deref().unwrap_or("local");
    let n = count.unwrap_or(5).clamp(1, 20);
    Ok(agent_core::preview_schedule(
        &cadence_type,
        &cadence_value,
        tz,
        n,
    ))
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn create_cronjob(
    state: State<'_, AppState>,
    name: String,
    cadence_type: String,
    cadence_value: String,
    prompt: String,
    target_type: Option<String>,
    target_id: Option<String>,
    project: Option<String>,
    skills: Vec<String>,
    permission_level: String,
    max_concurrency: Option<u32>,
    model: Option<String>,
    timezone: Option<String>,
    misfire_policy: Option<String>,
    timeout_secs: Option<u64>,
    max_retries: Option<u32>,
    enabled: Option<bool>,
) -> Result<agent_core::CronJob, String> {
    let input = agent_core::CreateCronJobInput {
        name,
        target_type: target_type
            .as_deref()
            .map(|raw| agent_core::CronTargetType::parse(raw).as_str().to_string())
            .unwrap_or_else(|| "prompt".to_string()),
        target_id,
        cadence_type,
        cadence_value,
        timezone: timezone.unwrap_or_else(|| "local".to_string()),
        prompt,
        project,
        skills,
        permission_level,
        max_concurrency,
        model,
        misfire_policy: misfire_policy
            .as_deref()
            .map(|raw| agent_core::MisfirePolicy::parse(raw).as_str().to_string())
            .unwrap_or_else(|| "skip".to_string()),
        timeout_secs: timeout_secs.unwrap_or(600),
        max_retries: max_retries.unwrap_or(0),
        enabled: enabled.unwrap_or(true),
    };
    let engine = state.cron_engine.clone();
    tokio::task::spawn_blocking(move || engine.create_job(input).map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("create_cronjob task failed: {e}"))?
}

#[tauri::command]
pub async fn update_cronjob(
    state: State<'_, AppState>,
    job: agent_core::CronJob,
) -> Result<agent_core::CronJob, String> {
    let engine = state.cron_engine.clone();
    let updated =
        tokio::task::spawn_blocking(move || engine.update_job(job).map_err(|e| e.to_string()))
            .await
            .map_err(|e| format!("update_cronjob task failed: {e}"))??;

    // Keep the job's dedicated chat session title & associated project in sync.
    let sm = state.session_manager.clone();
    let pm = state.project_manager.clone();
    let chat_sid = agent_core::cron_session_id(&updated.id);
    let title = cron_executor::cron_chat_title(&updated.name);
    let proj_opt = updated.project.clone();
    let _ = tokio::task::spawn_blocking(move || {
        if let Ok((project_id, cwd)) =
            cron_executor::resolve_project_and_cwd_for_cron(&pm, proj_opt.as_deref(), &chat_sid)
        {
            let _ = sm.sync_cron_session_metadata(&chat_sid, &project_id, &cwd, &title);
        }
    })
    .await;

    Ok(updated)
}

#[derive(serde::Serialize)]
pub(crate) struct OpenCronChatResponse {
    session_id: String,
    project_id: String,
}

#[tauri::command]
pub async fn open_cronjob_chat(
    state: State<'_, AppState>,
    id: String,
) -> Result<OpenCronChatResponse, String> {
    let job = state
        .cron_engine
        .get_job(&id)
        .ok_or_else(|| format!("Scheduled task '{id}' not found"))?;
    let chat_sid = agent_core::cron_session_id(&job.id);
    let title = cron_executor::cron_chat_title(&job.name);
    let model = job
        .model
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| state.brain_snapshot.read().current_model_name().to_string());
    let pm = state.project_manager.clone();
    let sm = state.session_manager.clone();
    let proj_opt = job.project.clone();
    let sid_clone = chat_sid.clone();
    let project_id = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let (project_id, cwd) =
            cron_executor::resolve_project_and_cwd_for_cron(&pm, proj_opt.as_deref(), &sid_clone)
                .map_err(|e| e.to_string())?;
        sm.ensure_cron_session(&sid_clone, &project_id, &cwd, &model, &title)
            .map_err(|e| e.to_string())?;
        Ok(project_id)
    })
    .await
    .map_err(|e| format!("open_cronjob_chat task failed: {e}"))??;

    Ok(OpenCronChatResponse {
        session_id: chat_sid,
        project_id,
    })
}

#[tauri::command]
pub async fn delete_cronjob(state: State<'_, AppState>, id: String) -> Result<(), String> {
    let engine = state.cron_engine.clone();
    tokio::task::spawn_blocking(move || engine.delete_job(&id).map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("delete_cronjob task failed: {e}"))?
}

#[tauri::command]
pub async fn toggle_cronjob(
    state: State<'_, AppState>,
    id: String,
    enabled: bool,
) -> Result<agent_core::CronJob, String> {
    let engine = state.cron_engine.clone();
    tokio::task::spawn_blocking(move || engine.toggle_job(&id, enabled).map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("toggle_cronjob task failed: {e}"))?
}

#[tauri::command]
pub async fn duplicate_cronjob(
    state: State<'_, AppState>,
    id: String,
) -> Result<agent_core::CronJob, String> {
    let engine = state.cron_engine.clone();
    tokio::task::spawn_blocking(move || engine.duplicate_job(&id).map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("duplicate_cronjob task failed: {e}"))?
}

#[tauri::command]
pub async fn run_cronjob_now(state: State<'_, AppState>, id: String) -> Result<String, String> {
    state
        .cron_engine
        .run_now(&id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn cancel_cronjob_run(
    state: State<'_, AppState>,
    run_id: String,
) -> Result<bool, String> {
    Ok(state.cron_engine.cancel_run(&run_id))
}

#[tauri::command]
pub async fn list_cronjob_runs(
    state: State<'_, AppState>,
    id: String,
    limit: Option<usize>,
) -> Result<Vec<agent_core::CronJobRun>, String> {
    let engine = state.cron_engine.clone();
    let lim = limit.unwrap_or(30).clamp(1, 200);
    tokio::task::spawn_blocking(move || {
        engine
            .list_runs_for_job(&id, lim)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("list_cronjob_runs task failed: {e}"))?
}
