//! Scheduled Task (Cronjob) engine — 24-byte Bitmask Cron compiler, event-driven
//! Min-Heap scheduler, indexed SQLite persistence, and pluggable task executor.

pub mod manager;
pub mod schedule;
pub mod store;
pub mod types;

pub use manager::{CronEngine, CronEventCallback, CronExecutionOutcome, CronScheduler, CronTaskExecutor};
pub use schedule::{CompiledCron, CronTimezone, SchedulePreview, ScheduleSpec, preview_schedule};
pub use store::CronjobStore;
pub use types::{
    CreateCronJobInput, CronDashboardSnapshot, CronDashboardStats, CronEvent, CronJob, CronJobRun,
    CronJobView, CronPermissionProfile, CronTargetType, MisfirePolicy, cron_session_id,
};
