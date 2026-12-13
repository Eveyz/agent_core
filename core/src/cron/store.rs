//! SQLite persistence layer for `cronjobs` and `cronjob_runs` with targeted
//! single-row updates, composite index lookups, zombie recovery, and pruning.

use chrono::{DateTime, Duration, Utc};
use rusqlite::{Connection, OptionalExtension, Result as SqlResult, Row, params};
use std::collections::HashMap;

use super::types::{CronJob, CronJobRun};

const JOB_SELECT_COLS: &str = "id, name, cadence_type, cadence_value, prompt, project, skills, \
    permission_level, max_concurrency, model, enabled, created_at, \
    target_type, target_id, timezone, misfire_policy, timeout_secs, max_retries, \
    next_run_at, last_run_at, last_status, updated_at";

const RUN_SELECT_COLS: &str = "id, cronjob_id, session_id, started_at, finished_at, status, \
    trigger_kind, duration_ms, output_preview, error_message, attempt";

fn parse_opt_dt(raw: Option<String>) -> Option<DateTime<Utc>> {
    raw.and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

fn row_to_job(row: &Row<'_>) -> SqlResult<CronJob> {
    let skills_str: String = row.get(6)?;
    let skills: Vec<String> = serde_json::from_str(&skills_str).unwrap_or_default();
    let created_at_str: String = row.get(11)?;
    let created_at = DateTime::parse_from_rfc3339(&created_at_str)
        .unwrap_or_default()
        .with_timezone(&Utc);
    let model: Option<String> = row.get::<_, Option<String>>(9)?.filter(|s| !s.is_empty());

    Ok(CronJob {
        id: row.get(0)?,
        name: row.get(1)?,
        cadence_type: row.get(2)?,
        cadence_value: row.get(3)?,
        prompt: row.get(4)?,
        project: row.get::<_, Option<String>>(5)?.filter(|s| !s.is_empty()),
        skills,
        permission_level: row.get(7)?,
        max_concurrency: row.get(8)?,
        model,
        enabled: row.get::<_, i32>(10)? != 0,
        created_at,
        target_type: row.get::<_, Option<String>>(12)?.unwrap_or_else(|| "prompt".into()),
        target_id: row.get::<_, Option<String>>(13)?.filter(|s| !s.is_empty()),
        timezone: row.get::<_, Option<String>>(14)?.unwrap_or_else(|| "local".into()),
        misfire_policy: row.get::<_, Option<String>>(15)?.unwrap_or_else(|| "skip".into()),
        timeout_secs: row.get::<_, Option<i64>>(16)?.unwrap_or(300).max(5) as u64,
        max_retries: row.get::<_, Option<i64>>(17)?.unwrap_or(0).clamp(0, 10) as u32,
        next_run_at: parse_opt_dt(row.get(18)?),
        last_run_at: parse_opt_dt(row.get(19)?),
        last_status: row.get(20)?,
        updated_at: parse_opt_dt(row.get(21)?),
    })
}

fn row_to_run(row: &Row<'_>) -> SqlResult<CronJobRun> {
    let started_str: String = row.get(3)?;
    let started_at = DateTime::parse_from_rfc3339(&started_str)
        .unwrap_or_default()
        .with_timezone(&Utc);
    Ok(CronJobRun {
        id: row.get(0)?,
        cronjob_id: row.get(1)?,
        session_id: row.get(2)?,
        started_at,
        finished_at: parse_opt_dt(row.get(4)?),
        status: row.get(5)?,
        trigger_kind: row
            .get::<_, Option<String>>(6)?
            .unwrap_or_else(|| "scheduled".into()),
        duration_ms: row.get::<_, Option<i64>>(7)?.map(|v| v.max(0) as u64),
        output_preview: row.get(8)?,
        error_message: row.get(9)?,
        attempt: row.get::<_, Option<i64>>(10)?.unwrap_or(1).max(1) as u32,
    })
}

pub struct CronjobStore;

impl CronjobStore {
    pub fn insert(db: &Connection, job: &CronJob) -> SqlResult<()> {
        let skills_json = serde_json::to_string(&job.skills).unwrap_or_else(|_| "[]".to_string());
        let updated = job.updated_at.unwrap_or(job.created_at).to_rfc3339();
        db.execute(
            "INSERT INTO cronjobs (
                id, name, cadence_type, cadence_value, prompt, project, skills,
                permission_level, max_concurrency, model, enabled, created_at,
                target_type, target_id, timezone, misfire_policy, timeout_secs, max_retries,
                next_run_at, last_run_at, last_status, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11, ?12,
                ?13, ?14, ?15, ?16, ?17, ?18,
                ?19, ?20, ?21, ?22
             )",
            params![
                job.id,
                job.name,
                job.cadence_type,
                job.cadence_value,
                job.prompt,
                job.project,
                skills_json,
                job.permission_level,
                job.max_concurrency,
                job.model,
                job.enabled as i32,
                job.created_at.to_rfc3339(),
                job.target_type,
                job.target_id,
                job.timezone,
                job.misfire_policy,
                job.timeout_secs as i64,
                job.max_retries as i64,
                job.next_run_at.map(|d| d.to_rfc3339()),
                job.last_run_at.map(|d| d.to_rfc3339()),
                job.last_status,
                updated,
            ],
        )?;
        Ok(())
    }

    pub fn update(db: &Connection, job: &CronJob) -> SqlResult<()> {
        let skills_json = serde_json::to_string(&job.skills).unwrap_or_else(|_| "[]".to_string());
        let updated = job.updated_at.unwrap_or_else(Utc::now).to_rfc3339();
        db.execute(
            "UPDATE cronjobs SET
                name=?1, cadence_type=?2, cadence_value=?3, prompt=?4, project=?5, skills=?6,
                permission_level=?7, max_concurrency=?8, model=?9, enabled=?10,
                target_type=?11, target_id=?12, timezone=?13, misfire_policy=?14,
                timeout_secs=?15, max_retries=?16, next_run_at=?17, updated_at=?18
             WHERE id=?19",
            params![
                job.name,
                job.cadence_type,
                job.cadence_value,
                job.prompt,
                job.project,
                skills_json,
                job.permission_level,
                job.max_concurrency,
                job.model,
                job.enabled as i32,
                job.target_type,
                job.target_id,
                job.timezone,
                job.misfire_policy,
                job.timeout_secs as i64,
                job.max_retries as i64,
                job.next_run_at.map(|d| d.to_rfc3339()),
                updated,
                job.id,
            ],
        )?;
        Ok(())
    }

    /// Targeted O(1) toggle update (replaces full-table scan + full-column overwrite).
    pub fn set_enabled(
        db: &Connection,
        id: &str,
        enabled: bool,
        next_run_at: Option<DateTime<Utc>>,
    ) -> SqlResult<usize> {
        db.execute(
            "UPDATE cronjobs SET enabled=?1, next_run_at=?2, updated_at=?3 WHERE id=?4",
            params![
                enabled as i32,
                next_run_at.map(|d| d.to_rfc3339()),
                Utc::now().to_rfc3339(),
                id,
            ],
        )
    }

    /// Targeted update of runtime scheduling pointers after a fire/completion.
    pub fn update_schedule_state(
        db: &Connection,
        id: &str,
        enabled: bool,
        next_run_at: Option<DateTime<Utc>>,
        last_run_at: Option<DateTime<Utc>>,
        last_status: Option<&str>,
    ) -> SqlResult<usize> {
        db.execute(
            "UPDATE cronjobs
             SET enabled=?1, next_run_at=?2, last_run_at=?3, last_status=?4, updated_at=?5
             WHERE id=?6",
            params![
                enabled as i32,
                next_run_at.map(|d| d.to_rfc3339()),
                last_run_at.map(|d| d.to_rfc3339()),
                last_status,
                Utc::now().to_rfc3339(),
                id,
            ],
        )
    }

    pub fn delete(db: &Connection, id: &str) -> SqlResult<()> {
        db.execute("DELETE FROM cronjobs WHERE id=?1", params![id])?;
        Ok(())
    }

    pub fn get(db: &Connection, id: &str) -> SqlResult<Option<CronJob>> {
        let sql = format!("SELECT {JOB_SELECT_COLS} FROM cronjobs WHERE id=?1");
        db.query_row(&sql, params![id], row_to_job).optional()
    }

    pub fn list(db: &Connection) -> SqlResult<Vec<CronJob>> {
        let sql = format!(
            "SELECT {JOB_SELECT_COLS} FROM cronjobs ORDER BY enabled DESC, created_at DESC"
        );
        let mut stmt = db.prepare(&sql)?;
        let rows = stmt.query_map([], row_to_job)?;
        let mut jobs = Vec::new();
        for job in rows {
            jobs.push(job?);
        }
        Ok(jobs)
    }

    // ── Execution history (`cronjob_runs`) ──────────────────────────

    pub fn insert_run(db: &Connection, run: &CronJobRun) -> SqlResult<()> {
        db.execute(
            "INSERT INTO cronjob_runs (
                id, cronjob_id, session_id, started_at, finished_at, status,
                trigger_kind, duration_ms, output_preview, error_message, attempt
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                run.id,
                run.cronjob_id,
                run.session_id,
                run.started_at.to_rfc3339(),
                run.finished_at.map(|d| d.to_rfc3339()),
                run.status,
                run.trigger_kind,
                run.duration_ms.map(|v| v as i64),
                run.output_preview,
                run.error_message,
                run.attempt as i64,
            ],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish_run(
        db: &Connection,
        run_id: &str,
        status: &str,
        finished_at: DateTime<Utc>,
        duration_ms: u64,
        session_id: Option<&str>,
        output_preview: Option<&str>,
        error_message: Option<&str>,
    ) -> SqlResult<usize> {
        db.execute(
            "UPDATE cronjob_runs
             SET status=?1, finished_at=?2, duration_ms=?3,
                 session_id=COALESCE(?4, session_id),
                 output_preview=?5, error_message=?6
             WHERE id=?7",
            params![
                status,
                finished_at.to_rfc3339(),
                duration_ms as i64,
                session_id,
                output_preview,
                error_message,
                run_id,
            ],
        )
    }

    pub fn list_runs_for_job(
        db: &Connection,
        cronjob_id: &str,
        limit: usize,
    ) -> SqlResult<Vec<CronJobRun>> {
        let sql = format!(
            "SELECT {RUN_SELECT_COLS} FROM cronjob_runs
             WHERE cronjob_id=?1
             ORDER BY started_at DESC
             LIMIT ?2"
        );
        let mut stmt = db.prepare(&sql)?;
        let rows = stmt.query_map(params![cronjob_id, limit.clamp(1, 500) as i64], row_to_run)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Single-query map of the latest run per cronjob (avoids N+1 queries on boot).
    pub fn latest_runs_by_job(db: &Connection) -> SqlResult<HashMap<String, CronJobRun>> {
        let sql = format!(
            "SELECT {RUN_SELECT_COLS} FROM cronjob_runs r
             WHERE r.rowid = (
                 SELECT r2.rowid FROM cronjob_runs r2
                 WHERE r2.cronjob_id = r.cronjob_id
                 ORDER BY r2.started_at DESC
                 LIMIT 1
             )"
        );
        let mut stmt = db.prepare(&sql)?;
        let rows = stmt.query_map([], row_to_run)?;
        let mut map = HashMap::new();
        for r in rows {
            let run = r?;
            map.insert(run.cronjob_id.clone(), run);
        }
        Ok(map)
    }

    /// Count `(total_runs, succeeded_runs)` within the trailing 24 hours.
    pub fn count_runs_last_24h(db: &Connection, now: DateTime<Utc>) -> SqlResult<(usize, usize)> {
        let since = (now - Duration::hours(24)).to_rfc3339();
        let (total, succeeded): (i64, i64) = db.query_row(
            "SELECT COUNT(*), COALESCE(SUM(CASE WHEN status = 'completed' THEN 1 ELSE 0 END), 0)
             FROM cronjob_runs
             WHERE started_at >= ?1",
            params![since],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok((total.max(0) as usize, succeeded.max(0) as usize))
    }

    /// Repair orphaned `'running'` rows left behind after a crash / forced quit.
    pub fn recover_interrupted_runs(db: &Connection) -> SqlResult<usize> {
        let now = Utc::now().to_rfc3339();
        db.execute(
            "UPDATE cronjob_runs
             SET status='interrupted', finished_at=?1,
                 error_message=COALESCE(error_message, 'App restarted while scheduled run was in progress')
             WHERE status='running'",
            params![now],
        )
    }

    /// Keep only the newest `keep_latest` run records per job to bound DB size.
    pub fn prune_old_runs(db: &Connection, cronjob_id: &str, keep_latest: usize) -> SqlResult<usize> {
        db.execute(
            "DELETE FROM cronjob_runs
             WHERE cronjob_id=?1
               AND id NOT IN (
                   SELECT id FROM cronjob_runs
                   WHERE cronjob_id=?1
                   ORDER BY started_at DESC
                   LIMIT ?2
               )",
            params![cronjob_id, keep_latest.max(10) as i64],
        )
    }
}
