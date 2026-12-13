//! Core data models for Scheduled Tasks (`CronJob`, `CronJobRun`, dashboard views, events).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

fn default_target_type() -> String {
    "prompt".to_string()
}

fn default_timezone() -> String {
    "local".to_string()
}

fn default_misfire_policy() -> String {
    "skip".to_string()
}

fn default_timeout_secs() -> u64 {
    300
}

fn default_trigger_kind() -> String {
    "scheduled".to_string()
}

fn default_attempt() -> u32 {
    1
}

/// Normalized execution target kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CronTargetType {
    Prompt,
    Workflow,
    Agent,
}

impl CronTargetType {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "workflow" => Self::Workflow,
            "agent" => Self::Agent,
            _ => Self::Prompt,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::Workflow => "workflow",
            Self::Agent => "agent",
        }
    }
}

/// Unattended security posture for scheduled runs.
///
/// Maps cleanly onto `AgentMode` + `PermissionConfig` + `OsSandboxMode` without
/// deadlocking background tasks on interactive approval modals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CronPermissionProfile {
    /// `AgentMode::Ask` + `OsSandboxMode::ReadOnly` (default, safest).
    ReadOnlySafe,
    /// `AgentMode::Build` + `PermissionMode::Permissive` + `OsSandboxMode::WorkspaceWrite`.
    /// Out-of-sandbox or destructive calls fail-closed (auto-denied & audited).
    WorkspaceAuto,
    /// `AgentMode::Build` + `PermissionMode::Developer` + `OsSandboxMode::WorkspaceWrite`.
    /// Non-readonly commands fail-closed unless whitelisted.
    Strict,
}

impl CronPermissionProfile {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "workspace_auto" | "read-write" | "read_write" | "auto" => Self::WorkspaceAuto,
            "strict" | "strict_approval" | "paranoid" => Self::Strict,
            _ => Self::ReadOnlySafe,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ReadOnlySafe => "read_only_safe",
            Self::WorkspaceAuto => "workspace_auto",
            Self::Strict => "strict",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MisfirePolicy {
    /// Skip missed ticks and wait for the next future occurrence (default).
    Skip,
    /// If missed within the catch-up window (15 min), run once immediately on boot/wake.
    RunOnce,
}

impl MisfirePolicy {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "run_once" | "catchup" => Self::RunOnce,
            _ => Self::Skip,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Skip => "skip",
            Self::RunOnce => "run_once",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CronJob {
    pub id: String,
    pub name: String,
    /// `"Interval"`, `"Hourly"`, `"Daily"`, `"Weekly"`, `"Monthly"`, `"Once"`, or `"Custom"`.
    pub cadence_type: String,
    pub cadence_value: String,
    pub prompt: String,
    pub project: Option<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    /// `"read_only_safe"`, `"workspace_auto"`, `"strict"` (also accepts legacy `"read-only"` / `"read-write"`).
    pub permission_level: String,
    pub max_concurrency: Option<u32>,
    pub model: Option<String>,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    #[serde(default = "default_target_type")]
    pub target_type: String,
    #[serde(default)]
    pub target_id: Option<String>,
    #[serde(default = "default_timezone")]
    pub timezone: String,
    #[serde(default = "default_misfire_policy")]
    pub misfire_policy: String,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub max_retries: u32,
    #[serde(default)]
    pub next_run_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub last_run_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub last_status: Option<String>,
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CronJobRun {
    pub id: String,
    pub cronjob_id: String,
    pub session_id: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    /// `"running"`, `"completed"`, `"failed"`, `"cancelled"`, `"skipped"`, `"interrupted"`.
    pub status: String,
    #[serde(default = "default_trigger_kind")]
    pub trigger_kind: String,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub output_preview: Option<String>,
    #[serde(default)]
    pub error_message: Option<String>,
    #[serde(default = "default_attempt")]
    pub attempt: u32,
}

/// Deterministic persistent chat session ID owned by a single scheduled task
/// (1 Cron Job = 1 dedicated chat thread under its associated Project).
pub fn cron_session_id(job_id: &str) -> String {
    format!("cron-{job_id}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CronJobView {
    #[serde(flatten)]
    pub job: CronJob,
    pub chat_session_id: String,
    pub human_schedule: String,
    pub active_run_count: usize,
    pub active_run_ids: Vec<String>,
    pub next_runs_preview: Vec<DateTime<Utc>>,
    pub last_run: Option<CronJobRun>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CronDashboardStats {
    pub total_jobs: usize,
    pub active_jobs: usize,
    pub paused_jobs: usize,
    pub running_now: usize,
    pub runs_24h: usize,
    pub succeeded_24h: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CronDashboardSnapshot {
    pub engine_running: bool,
    pub timezone_label: String,
    pub next_fire_at: Option<DateTime<Utc>>,
    pub stats: CronDashboardStats,
    pub jobs: Vec<CronJobView>,
}

/// Real-time push event emitted by [`crate::cron::CronEngine`] to UI listeners.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CronEvent {
    JobCreated { job_id: String },
    JobUpdated { job_id: String },
    JobDeleted { job_id: String },
    JobToggled { job_id: String, enabled: bool },
    RunStarted {
        job_id: String,
        run_id: String,
        trigger_kind: String,
        started_at: DateTime<Utc>,
    },
    RunFinished {
        job_id: String,
        run_id: String,
        status: String,
        session_id: Option<String>,
        duration_ms: u64,
        output_preview: Option<String>,
        error_message: Option<String>,
    },
}

/// Input parameters for creating a new scheduled job.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateCronJobInput {
    pub name: String,
    pub cadence_type: String,
    pub cadence_value: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default = "default_permission_level")]
    pub permission_level: String,
    #[serde(default)]
    pub max_concurrency: Option<u32>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default = "default_target_type")]
    pub target_type: String,
    #[serde(default)]
    pub target_id: Option<String>,
    #[serde(default = "default_timezone")]
    pub timezone: String,
    #[serde(default = "default_misfire_policy")]
    pub misfire_policy: String,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub max_retries: u32,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_permission_level() -> String {
    "read_only_safe".to_string()
}

fn default_enabled() -> bool {
    true
}
