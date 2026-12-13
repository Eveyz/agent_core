use anyhow::{Context, Result};
use parking_lot::{Mutex, MutexGuard};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const CURRENT_SCHEMA_VERSION: i64 = 6;
const READ_POOL_SIZE: usize = 4;

#[derive(Clone)]
pub struct Storage {
    db: Arc<Mutex<Connection>>,
    /// Dedicated read-only WAL connection pool (`PRAGMA query_only=ON`) for
    /// file-backed databases so UI listings, memory searches, and parallel
    /// subagent queries never stall behind a writer transaction.
    readers: Arc<Vec<Mutex<Connection>>>,
    next_reader: Arc<AtomicUsize>,
}

impl Storage {
    pub fn new(path: &str) -> Result<Self> {
        let expanded = if path.starts_with("~/") {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
            path.replacen("~", &home, 1)
        } else {
            path.to_string()
        };

        if let Some(parent) = Path::new(&expanded).parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create dir: {}", parent.display()))?;
        }

        let conn = Connection::open(&expanded)
            .with_context(|| format!("failed to open database: {expanded}"))?;

        // `busy_timeout` MUST come first so concurrent processes opening the DB
        // wait gracefully before `journal_mode=WAL` acquires a file lock.
        conn.execute_batch(
            "PRAGMA busy_timeout=5000;
             PRAGMA journal_mode=WAL;
             PRAGMA wal_autocheckpoint=1000;
             PRAGMA synchronous=NORMAL;
             PRAGMA temp_store=MEMORY;
             PRAGMA cache_size=-16000;
             PRAGMA mmap_size=67108864;
             PRAGMA journal_size_limit=67108864;
             PRAGMA auto_vacuum=INCREMENTAL;
             PRAGMA foreign_keys=ON;",
        )?;

        let user_version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap_or(0);

        if user_version < 2 {
            // ── Scheme B Schema Migration ────────────────────────────────
            // Older databases may lack the prompt/model/metadata columns on
            // session_messages. Migrate in place; never drop user session tables
            // during startup.
            let table_exists: bool = conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type='table' AND name='session_messages'",
                    [],
                    |_| Ok(true),
                )
                .unwrap_or(false);

            if table_exists {
                let mut stmt = conn.prepare("PRAGMA table_info(session_messages)")?;
                let existing: Vec<String> = stmt
                    .query_map([], |row| row.get::<_, String>(1))?
                    .filter_map(|r| r.ok())
                    .collect();
                drop(stmt);

                for (column, definition) in [
                    ("prompt_id", "TEXT NOT NULL DEFAULT ''"),
                    ("model", "TEXT DEFAULT ''"),
                    ("metadata", "TEXT DEFAULT '{}'"),
                ] {
                    if !existing.iter().any(|c| c == column) {
                        conn.execute(
                            &format!(
                                "ALTER TABLE session_messages ADD COLUMN {column} {definition}"
                            ),
                            [],
                        )
                        .with_context(|| format!("failed to add {column} to session_messages"))?;
                    }
                }
            }

            // Session-level pinned goal (survives Stop / resume).
            let sessions_exist: bool = conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type='table' AND name='sessions'",
                    [],
                    |_| Ok(true),
                )
                .unwrap_or(false);
            if sessions_exist {
                let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
                let existing: Vec<String> = stmt
                    .query_map([], |row| row.get::<_, String>(1))?
                    .filter_map(|r| r.ok())
                    .collect();
                drop(stmt);
                for (column, definition) in [
                    ("pinned_goal", "TEXT NOT NULL DEFAULT ''"),
                    ("goal_completed", "INTEGER NOT NULL DEFAULT 0"),
                    ("pinned", "INTEGER NOT NULL DEFAULT 0"),
                    ("pinned_at", "TEXT NOT NULL DEFAULT ''"),
                    ("active_skills", "TEXT NOT NULL DEFAULT '[]'"),
                    ("workspace_mode", "TEXT NOT NULL DEFAULT 'direct'"),
                    ("isolation_kind", "TEXT NOT NULL DEFAULT 'none'"),
                    ("worktree_branch", "TEXT NOT NULL DEFAULT ''"),
                    ("base_commit", "TEXT NOT NULL DEFAULT ''"),
                    ("source_project_path", "TEXT NOT NULL DEFAULT ''"),
                ] {
                    if !existing.iter().any(|c| c == column) {
                        conn.execute(
                            &format!("ALTER TABLE sessions ADD COLUMN {column} {definition}"),
                            [],
                        )
                        .with_context(|| format!("failed to add {column} to sessions"))?;
                    }
                }
            }

            // Sidebar pin for projects.
            let projects_exist: bool = conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type='table' AND name='projects'",
                    [],
                    |_| Ok(true),
                )
                .unwrap_or(false);
            if projects_exist {
                let mut stmt = conn.prepare("PRAGMA table_info(projects)")?;
                let existing: Vec<String> = stmt
                    .query_map([], |row| row.get::<_, String>(1))?
                    .filter_map(|r| r.ok())
                    .collect();
                drop(stmt);
                for (column, definition) in [
                    ("pinned", "INTEGER NOT NULL DEFAULT 0"),
                    ("pinned_at", "TEXT NOT NULL DEFAULT ''"),
                ] {
                    if !existing.iter().any(|c| c == column) {
                        conn.execute(
                            &format!("ALTER TABLE projects ADD COLUMN {column} {definition}"),
                            [],
                        )
                        .with_context(|| format!("failed to add {column} to projects"))?;
                    }
                }
            }
        }

        let mut storage = Self {
            db: Arc::new(Mutex::new(conn)),
            readers: Arc::new(Vec::new()),
            next_reader: Arc::new(AtomicUsize::new(0)),
        };

        if user_version < 2 {
            storage.init_tables()?;
            storage.add_column_if_not_exists(
                "agent_message_tasks",
                "attempt_count",
                "INTEGER NOT NULL DEFAULT 0",
            )?;
            storage.add_column_if_not_exists(
                "agent_messages",
                "priority",
                "INTEGER NOT NULL DEFAULT 0",
            )?;
            storage.add_column_if_not_exists(
                "agent_swarm_runs",
                "max_hops",
                "INTEGER NOT NULL DEFAULT 12",
            )?;
            storage.add_column_if_not_exists(
                "agent_swarm_runs",
                "hops_used",
                "INTEGER NOT NULL DEFAULT 0",
            )?;
            storage.add_column_if_not_exists("agent_swarm_runs", "completion_task_id", "TEXT")?;
            storage.add_column_if_not_exists("agent_swarm_runs", "completion_turn_id", "TEXT")?;
            storage.add_column_if_not_exists(
                "agent_swarm_runs",
                "workspace_id",
                "TEXT NOT NULL DEFAULT ''",
            )?;
            storage.add_column_if_not_exists(
                "agent_message_tasks",
                "worker_id",
                "TEXT NOT NULL DEFAULT ''",
            )?;
            storage.add_column_if_not_exists(
                "recall_memory",
                "reflection_sequence",
                "INTEGER NOT NULL DEFAULT 0",
            )?;
            storage.add_column_if_not_exists(
                "reflection_state",
                "last_reflected_sequence",
                "INTEGER NOT NULL DEFAULT 0",
            )?;
            storage.add_column_if_not_exists(
                "reflection_state",
                "claim_token",
                "TEXT NOT NULL DEFAULT ''",
            )?;
            storage.add_column_if_not_exists(
                "reflection_state",
                "last_error_at",
                "TEXT NOT NULL DEFAULT ''",
            )?;
            storage.add_column_if_not_exists(
                "reflection_facts",
                "agverse_owned",
                "INTEGER NOT NULL DEFAULT 0",
            )?;
            // P2 fact metadata: scope / status / provenance for lifecycle.
            storage.add_column_if_not_exists(
                "reflection_facts",
                "scope",
                "TEXT NOT NULL DEFAULT 'global'",
            )?;
            storage.add_column_if_not_exists(
                "reflection_facts",
                "status",
                "TEXT NOT NULL DEFAULT 'active'",
            )?;
            storage.add_column_if_not_exists(
                "reflection_facts",
                "source_session",
                "TEXT NOT NULL DEFAULT ''",
            )?;
            storage.add_column_if_not_exists(
                "reflection_facts",
                "updated_at",
                "TEXT NOT NULL DEFAULT ''",
            )?;
            storage.add_column_if_not_exists(
                "reflection_facts",
                "pinned",
                "INTEGER NOT NULL DEFAULT 0",
            )?;
            storage.add_column_if_not_exists(
                "reflection_facts",
                "short_id",
                "TEXT NOT NULL DEFAULT ''",
            )?;
            storage.add_column_if_not_exists(
                "agent_conversations",
                "title",
                "TEXT NOT NULL DEFAULT ''",
            )?;
            storage.add_column_if_not_exists(
                "agent_conversations",
                "instructions",
                "TEXT NOT NULL DEFAULT ''",
            )?;
            storage.add_column_if_not_exists(
                "agent_conversations",
                "last_read_sequence",
                "INTEGER NOT NULL DEFAULT 0",
            )?;
            storage.add_column_if_not_exists(
                "agent_swarm_runs",
                "channel_id",
                "TEXT NOT NULL DEFAULT ''",
            )?;
            storage.migrate_channel_schema()?;
            storage.initialize_reflection_sequence()?;
        }
        if user_version < 3 {
            storage.migrate_v3_indexes()?;
        }
        if user_version < 4 {
            storage.migrate_v4_channel_collaboration()?;
        }
        if user_version < 5 {
            storage.migrate_v5_cronjobs()?;
        }
        if user_version < 6 {
            storage.migrate_v6_session_perf_and_integrity()?;
        }
        if user_version < CURRENT_SCHEMA_VERSION {
            storage
                .db
                .lock()
                .execute_batch(&format!("PRAGMA user_version = {CURRENT_SCHEMA_VERSION};"))?;
        }
        storage.recover_reflection_file_operations()?;
        storage.init_read_pool(&expanded);
        Ok(storage)
    }

    /// Schema v3: drop redundant `idx_session_msgs` (duplicate of UNIQUE(session_id, msg_index))
    /// and add composite/lookup indexes covering sidebar listing, session-scoped recall,
    /// archival recency, agent memory, zombie prompt repair, channel lookups, and session deletes.
    fn migrate_v3_indexes(&self) -> Result<()> {
        let db = self.db.lock();
        db.execute_batch(
            "DROP INDEX IF EXISTS idx_session_msgs;
             CREATE INDEX IF NOT EXISTS idx_sessions_list
                 ON sessions(archived, session_type, updated_at DESC);
             CREATE INDEX IF NOT EXISTS idx_sessions_project_list
                 ON sessions(project_id, archived, session_type, updated_at DESC);
             CREATE INDEX IF NOT EXISTS idx_recall_session_created
                 ON recall_memory(session_id, created_at DESC);
             CREATE INDEX IF NOT EXISTS idx_archival_created
                 ON archival_memory(created_at DESC);
             CREATE INDEX IF NOT EXISTS idx_agent_memory_key_created
                 ON agent_memory(memory_key, created_at DESC);
             CREATE INDEX IF NOT EXISTS idx_agent_history_session
                 ON agent_history(session_id);
             CREATE INDEX IF NOT EXISTS idx_wf_runs_session
                 ON workflow_runs(session_id);
             CREATE INDEX IF NOT EXISTS idx_cronjob_runs_session
                 ON cronjob_runs(session_id);
             CREATE INDEX IF NOT EXISTS idx_conv_summaries_session
                 ON conversation_summaries(session_id);
             CREATE INDEX IF NOT EXISTS idx_prompts_running
                 ON prompts(status) WHERE status = 'running';
             CREATE INDEX IF NOT EXISTS idx_channel_entries_type
                 ON channel_entries(channel_id, entry_type, sequence DESC);",
        )?;
        Ok(())
    }

    /// Schema v4: ensure Lead-first/Roundtable channel collaboration columns and
    /// DAG handoff depth exist on pre-existing v3 databases (which skip `< 2`).
    fn migrate_v4_channel_collaboration(&self) -> Result<()> {
        self.add_column_if_not_exists(
            "agent_conversations",
            "room_board_json",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        self.add_column_if_not_exists(
            "agent_conversations",
            "workspace_mode",
            "TEXT NOT NULL DEFAULT 'isolated'",
        )?;
        self.add_column_if_not_exists(
            "agent_conversations",
            "collaboration_mode",
            "TEXT NOT NULL DEFAULT 'lead'",
        )?;
        self.add_column_if_not_exists(
            "channel_agent_turns",
            "objective",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        self.add_column_if_not_exists(
            "channel_agent_turns",
            "depth",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        Ok(())
    }

    /// Schema v5: upgrade `cronjobs` and `cronjob_runs` for real scheduled
    /// execution (target type, timezone, misfire/retry/timeout, precomputed
    /// `next_run_at`, execution telemetry) plus composite scheduling indexes.
    fn migrate_v5_cronjobs(&self) -> Result<()> {
        self.add_column_if_not_exists("cronjobs", "target_type", "TEXT NOT NULL DEFAULT 'prompt'")?;
        self.add_column_if_not_exists("cronjobs", "target_id", "TEXT")?;
        self.add_column_if_not_exists("cronjobs", "timezone", "TEXT NOT NULL DEFAULT 'local'")?;
        self.add_column_if_not_exists(
            "cronjobs",
            "misfire_policy",
            "TEXT NOT NULL DEFAULT 'skip'",
        )?;
        self.add_column_if_not_exists("cronjobs", "timeout_secs", "INTEGER NOT NULL DEFAULT 300")?;
        self.add_column_if_not_exists("cronjobs", "max_retries", "INTEGER NOT NULL DEFAULT 0")?;
        self.add_column_if_not_exists("cronjobs", "next_run_at", "TEXT")?;
        self.add_column_if_not_exists("cronjobs", "last_run_at", "TEXT")?;
        self.add_column_if_not_exists("cronjobs", "last_status", "TEXT")?;
        self.add_column_if_not_exists("cronjobs", "updated_at", "TEXT")?;

        self.add_column_if_not_exists(
            "cronjob_runs",
            "trigger_kind",
            "TEXT NOT NULL DEFAULT 'scheduled'",
        )?;
        self.add_column_if_not_exists("cronjob_runs", "duration_ms", "INTEGER")?;
        self.add_column_if_not_exists("cronjob_runs", "output_preview", "TEXT")?;
        self.add_column_if_not_exists("cronjob_runs", "error_message", "TEXT")?;
        self.add_column_if_not_exists("cronjob_runs", "attempt", "INTEGER NOT NULL DEFAULT 1")?;

        let db = self.db.lock();
        db.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_cronjobs_enabled_next
                 ON cronjobs(enabled, next_run_at);
             CREATE INDEX IF NOT EXISTS idx_cronjob_runs_job_started
                 ON cronjob_runs(cronjob_id, started_at DESC);
             CREATE INDEX IF NOT EXISTS idx_cronjob_runs_status
                 ON cronjob_runs(status) WHERE status = 'running';",
        )?;
        Ok(())
    }

    /// Schema v6: add prompt-scoped message index for O(log N) keyset-paginated
    /// tail resume, persist lightweight context-usage snapshots on `sessions`
    /// for instant idle ring queries, normalize NULL/empty `session_type` so
    /// sidebar listing uses composite indexes directly, and index
    /// `agent_messages(source_conversation_id)` for clean session deletion.
    fn migrate_v6_session_perf_and_integrity(&self) -> Result<()> {
        self.add_column_if_not_exists(
            "sessions",
            "usage_snapshot_json",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        let db = self.db.lock();
        db.execute_batch(
            "UPDATE sessions SET session_type = 'main'
                 WHERE session_type IS NULL OR session_type = '';
             CREATE INDEX IF NOT EXISTS idx_session_msgs_prompt
                 ON session_messages(session_id, prompt_id, msg_index);
             CREATE INDEX IF NOT EXISTS idx_agent_messages_source
                 ON agent_messages(source_conversation_id);",
        )?;
        Ok(())
    }

    /// Open a small pool of read-only WAL connections for file-backed DBs so
    /// concurrent `SELECT` queries run lock-free alongside an active writer.
    fn init_read_pool(&mut self, expanded_path: &str) {
        if expanded_path == ":memory:"
            || expanded_path.starts_with("file::memory:")
            || !Path::new(expanded_path).exists()
        {
            return;
        }
        let mut readers = Vec::with_capacity(READ_POOL_SIZE);
        for _ in 0..READ_POOL_SIZE {
            let Ok(rconn) = Connection::open_with_flags(
                expanded_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            ) else {
                break;
            };
            let _ = rconn.execute_batch(
                "PRAGMA query_only=ON;
                 PRAGMA busy_timeout=5000;
                 PRAGMA temp_store=MEMORY;
                 PRAGMA cache_size=-4000;
                 PRAGMA mmap_size=67108864;",
            );
            readers.push(Mutex::new(rconn));
        }
        if !readers.is_empty() {
            self.readers = Arc::new(readers);
        }
    }

    /// Run lightweight, non-blocking SQLite maintenance: refresh query-planner
    /// statistics, reclaim incremental freelist pages, and truncate WAL when idle
    /// (falling back to passive checkpoint if a concurrent reader holds a snapshot).
    pub fn maintain(&self) -> Result<()> {
        let db = self.db.lock();
        db.execute_batch(
            "PRAGMA optimize;
             PRAGMA incremental_vacuum(200);",
        )?;
        let busy: i64 = db
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
            .unwrap_or(1);
        if busy != 0 {
            let _ = db.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
        }
        Ok(())
    }

    fn init_tables(&self) -> Result<()> {
        let db = self.db.lock();

        db.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS memory_blocks (
                id TEXT PRIMARY KEY,
                label TEXT NOT NULL,
                content TEXT NOT NULL,
                max_chars INTEGER DEFAULT 2000,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS recall_memory (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                embedding BLOB,
                importance REAL DEFAULT 0.5,
                memory_strength REAL DEFAULT 1.0,
                access_count INTEGER DEFAULT 0,
                last_accessed_at TEXT,
                category TEXT DEFAULT 'Conversation',
                created_at TEXT NOT NULL,
                reflection_sequence INTEGER NOT NULL DEFAULT 0
            );

            CREATE INDEX IF NOT EXISTS idx_recall_session ON recall_memory(session_id);
            CREATE INDEX IF NOT EXISTS idx_recall_created ON recall_memory(created_at);

            CREATE TABLE IF NOT EXISTS archival_memory (
                id TEXT PRIMARY KEY,
                content TEXT NOT NULL,
                embedding BLOB,
                metadata TEXT,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS conversation_summaries (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                summary TEXT NOT NULL,
                message_range TEXT NOT NULL,
                embedding BLOB,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS reflection_state (
                session_id TEXT PRIMARY KEY,
                last_reflected_sequence INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL DEFAULT 'idle',
                last_attempt_at TEXT NOT NULL DEFAULT '',
                last_success_at TEXT NOT NULL DEFAULT '',
                last_error TEXT NOT NULL DEFAULT '',
                last_error_at TEXT NOT NULL DEFAULT '',
                claim_token TEXT NOT NULL DEFAULT '',
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_reflection_state_updated
                ON reflection_state(updated_at);

            CREATE TABLE IF NOT EXISTS reflection_facts (
                fact_key TEXT PRIMARY KEY,
                content TEXT NOT NULL,
                section TEXT NOT NULL,
                archival_id TEXT NOT NULL,
                agverse_owned INTEGER NOT NULL DEFAULT 0,
                scope TEXT NOT NULL DEFAULT 'global',
                status TEXT NOT NULL DEFAULT 'active',
                pinned INTEGER NOT NULL DEFAULT 0,
                short_id TEXT NOT NULL DEFAULT '',
                source_session TEXT NOT NULL DEFAULT '',
                updated_at TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS reflection_changelog (
                id TEXT PRIMARY KEY,
                action TEXT NOT NULL,
                fact_key TEXT NOT NULL,
                short_id TEXT NOT NULL DEFAULT '',
                section TEXT NOT NULL,
                scope TEXT NOT NULL DEFAULT 'global',
                old_content TEXT NOT NULL DEFAULT '',
                new_content TEXT NOT NULL DEFAULT '',
                reason TEXT NOT NULL DEFAULT '',
                source_session TEXT NOT NULL DEFAULT '',
                undone INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_reflection_changelog_created
                ON reflection_changelog(created_at DESC);

            CREATE TABLE IF NOT EXISTS reflection_fact_sources (
                fact_key TEXT NOT NULL,
                session_id TEXT NOT NULL,
                created_at TEXT NOT NULL,
                PRIMARY KEY (fact_key, session_id)
            );

            CREATE TABLE IF NOT EXISTS reflection_control (
                singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                enabled INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL
            );

            INSERT OR IGNORE INTO reflection_control(singleton, enabled, updated_at)
                VALUES (1, 0, '');

            CREATE TABLE IF NOT EXISTS reflection_file_operations (
                id TEXT PRIMARY KEY,
                path TEXT NOT NULL,
                original_content TEXT,
                updated_content TEXT NOT NULL,
                state TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS deleted_reflection_sessions (
                session_id TEXT PRIMARY KEY,
                deleted_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS projects (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                path TEXT NOT NULL,
                pinned INTEGER NOT NULL DEFAULT 0,
                pinned_at TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT 'Untitled',
                summary TEXT NOT NULL DEFAULT '',
                start_time TEXT NOT NULL,
                end_time TEXT,
                message_count INTEGER DEFAULT 0,
                prompt_count INTEGER DEFAULT 0,
                cwd TEXT DEFAULT '',
                model_used TEXT DEFAULT '',
                tags TEXT DEFAULT '[]',
                archived INTEGER DEFAULT 0,
                parent_session_id TEXT DEFAULT '',
                session_type TEXT DEFAULT 'main',
                project_id TEXT DEFAULT '',
                process_time_ms INTEGER DEFAULT 0,
                thought_time_ms INTEGER DEFAULT 0,
                mode TEXT NOT NULL DEFAULT 'build',
                pinned_goal TEXT NOT NULL DEFAULT '',
                goal_completed INTEGER NOT NULL DEFAULT 0,
                pinned INTEGER NOT NULL DEFAULT 0,
                pinned_at TEXT NOT NULL DEFAULT '',
                active_skills TEXT NOT NULL DEFAULT '[]',
                workspace_mode TEXT NOT NULL DEFAULT 'direct',
                isolation_kind TEXT NOT NULL DEFAULT 'none',
                worktree_branch TEXT NOT NULL DEFAULT '',
                base_commit TEXT NOT NULL DEFAULT '',
                source_project_path TEXT NOT NULL DEFAULT '',
                usage_snapshot_json TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_sessions_updated ON sessions(updated_at);
            CREATE INDEX IF NOT EXISTS idx_sessions_archived ON sessions(archived);
            CREATE INDEX IF NOT EXISTS idx_sessions_parent ON sessions(parent_session_id);

            CREATE TABLE IF NOT EXISTS subagent_lineage (
                session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
                parent_session_id TEXT NOT NULL DEFAULT '',
                parent_run_id TEXT NOT NULL DEFAULT '',
                parent_call_id TEXT NOT NULL DEFAULT '',
                child_run_id TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_subagent_lineage_parent_run
                ON subagent_lineage(parent_run_id, parent_call_id);

            CREATE TABLE IF NOT EXISTS prompts (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                turn_index INTEGER NOT NULL,
                model TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'completed',
                token_usage TEXT NOT NULL DEFAULT '{}',
                started_at TEXT,
                ended_at TEXT,
                created_at TEXT NOT NULL,
                UNIQUE(session_id, turn_index)
            );

            CREATE INDEX IF NOT EXISTS idx_prompts_session ON prompts(session_id);

            CREATE TABLE IF NOT EXISTS session_messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                prompt_id TEXT NOT NULL DEFAULT '',
                msg_index INTEGER NOT NULL,
                role TEXT NOT NULL,
                content TEXT DEFAULT '',
                tool_calls TEXT DEFAULT '[]',
                tool_call_id TEXT DEFAULT '',
                name TEXT DEFAULT '',
                model TEXT DEFAULT '',
                metadata TEXT DEFAULT '{}',
                created_at TEXT NOT NULL,
                UNIQUE(session_id, msg_index)
            );

            CREATE TABLE IF NOT EXISTS session_model_windows (
                session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
                source_message_count INTEGER NOT NULL,
                source_prefix_sha256 TEXT NOT NULL,
                model_id TEXT NOT NULL DEFAULT '',
                messages_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_session_msgs ON session_messages(session_id);

            CREATE TABLE IF NOT EXISTS session_artifacts (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                prompt_id TEXT NOT NULL DEFAULT '',
                kind TEXT NOT NULL DEFAULT 'file',
                name TEXT NOT NULL,
                path TEXT NOT NULL,
                relative_path TEXT NOT NULL DEFAULT '',
                source_tool TEXT NOT NULL DEFAULT '',
                size_bytes INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                UNIQUE(session_id, path)
            );
            CREATE INDEX IF NOT EXISTS idx_session_artifacts_session
                ON session_artifacts(session_id, updated_at DESC);

            CREATE TABLE IF NOT EXISTS session_plans (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                title TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'parked',
                source_prompt_id TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_session_plans_session
                ON session_plans(session_id);
            CREATE INDEX IF NOT EXISTS idx_session_plans_status
                ON session_plans(session_id, status);
            CREATE INDEX IF NOT EXISTS idx_session_plans_prompt
                ON session_plans(session_id, source_prompt_id);

            CREATE TABLE IF NOT EXISTS session_plan_items (
                plan_id TEXT NOT NULL REFERENCES session_plans(id) ON DELETE CASCADE,
                item_id TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'pending',
                depends_on TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL,
                completed_at TEXT,
                PRIMARY KEY (plan_id, item_id)
            );
            CREATE INDEX IF NOT EXISTS idx_session_plan_items_plan
                ON session_plan_items(plan_id);

            CREATE TABLE IF NOT EXISTS cronjobs (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                cadence_type TEXT NOT NULL,
                cadence_value TEXT NOT NULL,
                prompt TEXT NOT NULL,
                project TEXT,
                skills TEXT NOT NULL DEFAULT '[]',
                permission_level TEXT NOT NULL,
                max_concurrency INTEGER,
                model TEXT DEFAULT '',
                enabled INTEGER NOT NULL DEFAULT 1,
                created_at TEXT NOT NULL,
                target_type TEXT NOT NULL DEFAULT 'prompt',
                target_id TEXT,
                timezone TEXT NOT NULL DEFAULT 'local',
                misfire_policy TEXT NOT NULL DEFAULT 'skip',
                timeout_secs INTEGER NOT NULL DEFAULT 300,
                max_retries INTEGER NOT NULL DEFAULT 0,
                next_run_at TEXT,
                last_run_at TEXT,
                last_status TEXT,
                updated_at TEXT
            );

            CREATE TABLE IF NOT EXISTS cronjob_runs (
                id TEXT PRIMARY KEY,
                cronjob_id TEXT NOT NULL REFERENCES cronjobs(id) ON DELETE CASCADE,
                session_id TEXT,
                started_at TEXT NOT NULL,
                finished_at TEXT,
                status TEXT NOT NULL,
                trigger_kind TEXT NOT NULL DEFAULT 'scheduled',
                duration_ms INTEGER,
                output_preview TEXT,
                error_message TEXT,
                attempt INTEGER NOT NULL DEFAULT 1
            );

            -- ── PLAN-0009: User-Defined Agents & Multi-Agent Workflow ──

            CREATE TABLE IF NOT EXISTS agents (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                system_prompt TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL DEFAULT '',
                skills TEXT NOT NULL DEFAULT '[]',
                tools TEXT NOT NULL DEFAULT '[]',
                permission_mode TEXT NOT NULL DEFAULT 'standard',
                permission_rules TEXT NOT NULL DEFAULT '[]',
                max_iterations INTEGER NOT NULL DEFAULT 50,
                max_context_tokens INTEGER NOT NULL DEFAULT 32000,
                memory_enabled INTEGER NOT NULL DEFAULT 1,
                memory_group TEXT NOT NULL DEFAULT '',
                icon TEXT NOT NULL DEFAULT '',
                color TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_agents_name ON agents(name);

            CREATE TABLE IF NOT EXISTS agent_memory (
                id TEXT PRIMARY KEY,
                agent_id TEXT NOT NULL,
                memory_key TEXT NOT NULL,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                embedding BLOB,
                importance REAL DEFAULT 0.5,
                memory_strength REAL DEFAULT 1.0,
                access_count INTEGER DEFAULT 0,
                last_accessed_at TEXT,
                category TEXT DEFAULT 'Conversation',
                source TEXT DEFAULT 'conversation',
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_agent_memory_key ON agent_memory(memory_key);
            CREATE INDEX IF NOT EXISTS idx_agent_memory_created ON agent_memory(created_at);

            CREATE TABLE IF NOT EXISTS agent_history (
                id TEXT PRIMARY KEY,
                agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
                session_id TEXT NOT NULL,
                workflow_run_id TEXT DEFAULT '',
                trigger TEXT NOT NULL DEFAULT 'manual',
                input TEXT NOT NULL,
                output TEXT NOT NULL DEFAULT '',
                iterations_used INTEGER DEFAULT 0,
                success INTEGER NOT NULL DEFAULT 1,
                model_used TEXT NOT NULL DEFAULT '',
                token_input INTEGER DEFAULT 0,
                token_output INTEGER DEFAULT 0,
                process_time_ms INTEGER DEFAULT 0,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_agent_history_agent ON agent_history(agent_id);
            CREATE INDEX IF NOT EXISTS idx_agent_history_workflow ON agent_history(workflow_run_id);

            -- Local, A2A-inspired agent messaging. Agent ids and display names
            -- are deliberately snapshotted instead of foreign-keyed so deleting
            -- an agent definition does not erase the audit trail.
            CREATE TABLE IF NOT EXISTS agent_conversations (
                id TEXT PRIMARY KEY,
                agent_id TEXT NOT NULL,
                project_id TEXT NOT NULL DEFAULT '',
                session_id TEXT NOT NULL UNIQUE REFERENCES sessions(id) ON DELETE CASCADE,
                title TEXT NOT NULL DEFAULT '',
                instructions TEXT NOT NULL DEFAULT '',
                unread_count INTEGER NOT NULL DEFAULT 0,
                last_read_sequence INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_agent_conversations_agent
                ON agent_conversations(agent_id, updated_at);
            CREATE INDEX IF NOT EXISTS idx_agent_conversations_project
                ON agent_conversations(project_id, updated_at);

            CREATE TABLE IF NOT EXISTS channel_memberships (
                channel_id TEXT NOT NULL REFERENCES agent_conversations(id) ON DELETE CASCADE,
                agent_id TEXT NOT NULL,
                role TEXT NOT NULL,
                joined_at TEXT NOT NULL,
                PRIMARY KEY (channel_id, agent_id)
            );

            CREATE INDEX IF NOT EXISTS idx_channel_memberships_agent
                ON channel_memberships(agent_id, joined_at);

            CREATE TABLE IF NOT EXISTS channel_entries (
                id TEXT PRIMARY KEY,
                channel_id TEXT NOT NULL REFERENCES agent_conversations(id) ON DELETE CASCADE,
                run_id TEXT,
                entry_type TEXT NOT NULL,
                author TEXT NOT NULL,
                payload TEXT NOT NULL DEFAULT '{}',
                sequence INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                UNIQUE(channel_id, sequence)
            );

            CREATE INDEX IF NOT EXISTS idx_channel_entries_channel
                ON channel_entries(channel_id, sequence);

            CREATE TABLE IF NOT EXISTS channel_runs (
                id TEXT PRIMARY KEY,
                channel_id TEXT NOT NULL REFERENCES agent_conversations(id) ON DELETE CASCADE,
                lead_agent_id TEXT NOT NULL,
                status TEXT NOT NULL,
                goal TEXT NOT NULL DEFAULT '',
                max_messages INTEGER NOT NULL DEFAULT 32,
                messages_used INTEGER NOT NULL DEFAULT 0,
                max_turns INTEGER NOT NULL DEFAULT 16,
                turns_used INTEGER NOT NULL DEFAULT 0,
                max_hops INTEGER NOT NULL DEFAULT 12,
                hops_used INTEGER NOT NULL DEFAULT 0,
                summary TEXT NOT NULL DEFAULT '',
                error TEXT NOT NULL DEFAULT '',
                workspace_id TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                completed_at TEXT
            );

            CREATE INDEX IF NOT EXISTS idx_channel_runs_channel
                ON channel_runs(channel_id, updated_at);

            CREATE TABLE IF NOT EXISTS agent_messages (
                id TEXT PRIMARY KEY,
                schema_version TEXT NOT NULL,
                context_id TEXT NOT NULL,
                from_agent_id TEXT NOT NULL,
                from_revision_id TEXT NOT NULL,
                from_display_name TEXT NOT NULL,
                to_agent_id TEXT NOT NULL,
                to_revision_id TEXT NOT NULL,
                to_display_name TEXT NOT NULL,
                kind TEXT NOT NULL,
                parts TEXT NOT NULL,
                correlation_id TEXT NOT NULL,
                reply_to TEXT,
                source_conversation_id TEXT NOT NULL REFERENCES agent_conversations(id),
                target_conversation_id TEXT NOT NULL REFERENCES agent_conversations(id),
                project_id TEXT NOT NULL DEFAULT '',
                idempotency_key TEXT NOT NULL UNIQUE,
                hop_count INTEGER NOT NULL,
                priority INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_agent_messages_context
                ON agent_messages(context_id, created_at);
            CREATE INDEX IF NOT EXISTS idx_agent_messages_target
                ON agent_messages(target_conversation_id, created_at);

            CREATE TABLE IF NOT EXISTS agent_message_tasks (
                id TEXT PRIMARY KEY,
                message_id TEXT NOT NULL UNIQUE REFERENCES agent_messages(id),
                recipient_agent_id TEXT NOT NULL,
                recipient_conversation_id TEXT NOT NULL REFERENCES agent_conversations(id),
                status TEXT NOT NULL,
                output_message_id TEXT REFERENCES agent_messages(id),
                error TEXT NOT NULL DEFAULT '',
                attempt_count INTEGER NOT NULL DEFAULT 0,
                worker_id TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_agent_message_tasks_status
                ON agent_message_tasks(status, updated_at);

            CREATE TABLE IF NOT EXISTS agent_message_events (
                sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                conversation_id TEXT NOT NULL REFERENCES agent_conversations(id) ON DELETE CASCADE,
                event_type TEXT NOT NULL,
                message_id TEXT,
                task_id TEXT,
                payload TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_agent_message_events_conversation
                ON agent_message_events(conversation_id, sequence);

            CREATE TABLE IF NOT EXISTS agent_swarm_runs (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL DEFAULT '',
                root_agent_id TEXT NOT NULL,
                goal TEXT NOT NULL,
                status TEXT NOT NULL,
                max_messages INTEGER NOT NULL,
                messages_used INTEGER NOT NULL DEFAULT 0,
                max_turns INTEGER NOT NULL,
                turns_used INTEGER NOT NULL DEFAULT 0,
                max_hops INTEGER NOT NULL DEFAULT 12,
                hops_used INTEGER NOT NULL DEFAULT 0,
                summary TEXT NOT NULL DEFAULT '',
                error TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                completed_at TEXT,
                completion_task_id TEXT,
                completion_turn_id TEXT,
                workspace_id TEXT NOT NULL DEFAULT ''
            );

            CREATE INDEX IF NOT EXISTS idx_agent_swarm_runs_project
                ON agent_swarm_runs(project_id, updated_at);

            CREATE TABLE IF NOT EXISTS agent_swarm_workspaces (
                id TEXT PRIMARY KEY,
                run_id TEXT NOT NULL UNIQUE REFERENCES agent_swarm_runs(id) ON DELETE CASCADE,
                kind TEXT NOT NULL,
                canonical_root TEXT NOT NULL,
                lock_key TEXT NOT NULL,
                ownership TEXT NOT NULL,
                cleanup_policy TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_agent_swarm_workspaces_lock
                ON agent_swarm_workspaces(lock_key);

            CREATE TABLE IF NOT EXISTS agent_swarm_active_turns (
                run_id TEXT NOT NULL REFERENCES agent_swarm_runs(id) ON DELETE CASCADE,
                turn_id TEXT NOT NULL,
                agent_id TEXT NOT NULL,
                lane TEXT NOT NULL,
                started_at TEXT NOT NULL,
                PRIMARY KEY (run_id, turn_id)
            );

            CREATE TABLE IF NOT EXISTS agent_swarm_participants (
                run_id TEXT NOT NULL REFERENCES agent_swarm_runs(id) ON DELETE CASCADE,
                agent_id TEXT NOT NULL,
                joined_at TEXT NOT NULL,
                PRIMARY KEY(run_id, agent_id)
            );

            CREATE TABLE IF NOT EXISTS agent_swarm_messages (
                run_id TEXT NOT NULL REFERENCES agent_swarm_runs(id) ON DELETE CASCADE,
                message_id TEXT NOT NULL REFERENCES agent_messages(id),
                PRIMARY KEY(run_id, message_id)
            );

            CREATE TABLE IF NOT EXISTS agent_swarm_events (
                sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                run_id TEXT NOT NULL REFERENCES agent_swarm_runs(id) ON DELETE CASCADE,
                event_type TEXT NOT NULL,
                payload TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_agent_swarm_events_run
                ON agent_swarm_events(run_id, sequence);

            CREATE TABLE IF NOT EXISTS workflows (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                input_schema TEXT NOT NULL DEFAULT '{}',
                trust_mode TEXT NOT NULL DEFAULT 'inherit',
                max_concurrent INTEGER DEFAULT 3,
                on_node_failure TEXT NOT NULL DEFAULT 'abort',
                config TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS workflow_nodes (
                id TEXT PRIMARY KEY,
                workflow_id TEXT NOT NULL REFERENCES workflows(id) ON DELETE CASCADE,
                node_type TEXT NOT NULL,
                label TEXT NOT NULL DEFAULT '',
                agent_id TEXT DEFAULT '',
                config TEXT NOT NULL DEFAULT '{}',
                position_x REAL DEFAULT 0,
                position_y REAL DEFAULT 0,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_wf_nodes_workflow ON workflow_nodes(workflow_id);

            CREATE TABLE IF NOT EXISTS workflow_edges (
                id TEXT PRIMARY KEY,
                workflow_id TEXT NOT NULL REFERENCES workflows(id) ON DELETE CASCADE,
                source_node_id TEXT NOT NULL REFERENCES workflow_nodes(id) ON DELETE CASCADE,
                target_node_id TEXT NOT NULL REFERENCES workflow_nodes(id) ON DELETE CASCADE,
                source_handle TEXT DEFAULT '',
                target_handle TEXT DEFAULT '',
                label TEXT NOT NULL DEFAULT '',
                condition TEXT NOT NULL DEFAULT '',
                data_mapping TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_wf_edges_workflow ON workflow_edges(workflow_id);
            CREATE INDEX IF NOT EXISTS idx_wf_edges_source ON workflow_edges(source_node_id);
            CREATE INDEX IF NOT EXISTS idx_wf_edges_target ON workflow_edges(target_node_id);

            CREATE TABLE IF NOT EXISTS workflow_runs (
                id TEXT PRIMARY KEY,
                workflow_id TEXT NOT NULL REFERENCES workflows(id) ON DELETE CASCADE,
                session_id TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                input TEXT NOT NULL DEFAULT '{}',
                output TEXT NOT NULL DEFAULT '{}',
                error TEXT NOT NULL DEFAULT '',
                total_token_input INTEGER DEFAULT 0,
                total_token_output INTEGER DEFAULT 0,
                started_at TEXT NOT NULL,
                finished_at TEXT,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_wf_runs_workflow ON workflow_runs(workflow_id);
            CREATE INDEX IF NOT EXISTS idx_wf_runs_status ON workflow_runs(status);

            CREATE TABLE IF NOT EXISTS workflow_run_node_results (
                id TEXT PRIMARY KEY,
                workflow_run_id TEXT NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
                node_id TEXT NOT NULL,
                agent_history_id TEXT DEFAULT '',
                status TEXT NOT NULL DEFAULT 'pending',
                input TEXT NOT NULL DEFAULT '{}',
                output TEXT NOT NULL DEFAULT '{}',
                error TEXT NOT NULL DEFAULT '',
                token_input INTEGER DEFAULT 0,
                token_output INTEGER DEFAULT 0,
                cost_usd REAL DEFAULT 0.0,
                latency_ms INTEGER DEFAULT 0,
                started_at TEXT,
                finished_at TEXT,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_wf_run_nodes ON workflow_run_node_results(workflow_run_id);
                        ",
        )?;

        // FTS5 full-text search indexes + triggers for automatic sync
        db.execute_batch(
            "
            CREATE VIRTUAL TABLE IF NOT EXISTS recall_memory_fts USING fts5(content, tokenize='unicode61');
            CREATE VIRTUAL TABLE IF NOT EXISTS archival_memory_fts USING fts5(content, tokenize='unicode61');

            CREATE TRIGGER IF NOT EXISTS recall_fts_ai AFTER INSERT ON recall_memory BEGIN
                INSERT INTO recall_memory_fts(rowid, content) VALUES (new.rowid, new.content);
            END;
            CREATE TRIGGER IF NOT EXISTS recall_fts_ad AFTER DELETE ON recall_memory BEGIN
                DELETE FROM recall_memory_fts WHERE rowid = old.rowid;
            END;
            CREATE TRIGGER IF NOT EXISTS recall_fts_au AFTER UPDATE ON recall_memory BEGIN
                DELETE FROM recall_memory_fts WHERE rowid = old.rowid;
                INSERT INTO recall_memory_fts(rowid, content) VALUES (new.rowid, new.content);
            END;

            CREATE TRIGGER IF NOT EXISTS archival_fts_ai AFTER INSERT ON archival_memory BEGIN
                INSERT INTO archival_memory_fts(rowid, content) VALUES (new.rowid, new.content);
            END;
            CREATE TRIGGER IF NOT EXISTS archival_fts_ad AFTER DELETE ON archival_memory BEGIN
                DELETE FROM archival_memory_fts WHERE rowid = old.rowid;
            END;
            CREATE TRIGGER IF NOT EXISTS archival_fts_au AFTER UPDATE ON archival_memory BEGIN
                DELETE FROM archival_memory_fts WHERE rowid = old.rowid;
                INSERT INTO archival_memory_fts(rowid, content) VALUES (new.rowid, new.content);
            END;

            INSERT OR IGNORE INTO recall_memory_fts(rowid, content) SELECT rowid, content FROM recall_memory;
            INSERT OR IGNORE INTO archival_memory_fts(rowid, content) SELECT rowid, content FROM archival_memory;

            -- FTS5 for agent_memory (PLAN-0009 per-agent memory)
            CREATE VIRTUAL TABLE IF NOT EXISTS agent_memory_fts USING fts5(content, tokenize='unicode61');

            CREATE TRIGGER IF NOT EXISTS agent_memory_fts_ai AFTER INSERT ON agent_memory BEGIN
                INSERT INTO agent_memory_fts(rowid, content) VALUES (new.rowid, new.content);
            END;
            CREATE TRIGGER IF NOT EXISTS agent_memory_fts_ad AFTER DELETE ON agent_memory BEGIN
                DELETE FROM agent_memory_fts WHERE rowid = old.rowid;
            END;
            CREATE TRIGGER IF NOT EXISTS agent_memory_fts_au AFTER UPDATE ON agent_memory BEGIN
                DELETE FROM agent_memory_fts WHERE rowid = old.rowid;
                INSERT INTO agent_memory_fts(rowid, content) VALUES (new.rowid, new.content);
            END;

            INSERT OR IGNORE INTO agent_memory_fts(rowid, content) SELECT rowid, content FROM agent_memory;
            ",
        )?;

        Ok(())
    }

    pub fn conn(&self) -> MutexGuard<'_, Connection> {
        self.db.lock()
    }

    /// Acquire a read-only WAL connection from the reader pool (falls back to
    /// the primary connection for `:memory:` databases). Tries non-blocking
    /// acquisition across all slots before blocking so concurrent readers do
    /// not contend with each other or with an active writer.
    pub fn read_conn(&self) -> MutexGuard<'_, Connection> {
        let len = self.readers.len();
        if len == 0 {
            return self.db.lock();
        }
        let start = self.next_reader.fetch_add(1, Ordering::Relaxed) % len;
        for offset in 0..len {
            let idx = (start + offset) % len;
            if let Some(guard) = self.readers[idx].try_lock() {
                return guard;
            }
        }
        self.readers[start].lock()
    }

    fn initialize_reflection_sequence(&self) -> Result<()> {
        let db = self.db.lock();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS reflection_sequence_counter (
                singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                value INTEGER NOT NULL
            );
            INSERT OR IGNORE INTO reflection_sequence_counter(singleton, value) VALUES (1, 0);
            UPDATE recall_memory SET reflection_sequence = rowid WHERE reflection_sequence = 0;
            UPDATE reflection_sequence_counter SET value = MAX(
                value,
                COALESCE((SELECT MAX(reflection_sequence) FROM recall_memory), 0)
            ) WHERE singleton = 1;
            CREATE UNIQUE INDEX IF NOT EXISTS idx_recall_reflection_sequence
                ON recall_memory(reflection_sequence);",
        )?;
        Ok(())
    }

    fn recover_reflection_file_operations(&self) -> Result<()> {
        let operations: Vec<(String, String, Option<String>, String, String)> = {
            let db = self.db.lock();
            let mut stmt = db.prepare(
                "SELECT id, path, original_content, updated_content, state \
                 FROM reflection_file_operations ORDER BY created_at",
            )?;
            stmt.query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (id, path, original, updated, state) in operations {
            let path = std::path::PathBuf::from(path);
            let target = if state == "committed" {
                Some(updated)
            } else {
                original
            };
            if let Some(content) = target {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let temp = path
                    .with_extension(format!("reflection-recovery-{}.tmp", uuid::Uuid::new_v4()));
                std::fs::write(&temp, content)?;
                std::fs::rename(temp, &path)?;
            } else if let Err(e) = std::fs::remove_file(&path)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                return Err(e.into());
            }
            self.db
                .lock()
                .execute("DELETE FROM reflection_file_operations WHERE id = ?1", [id])?;
        }
        Ok(())
    }

    fn migrate_channel_schema(&self) -> Result<()> {
        self.drop_agent_project_unique_if_present()?;
        self.backfill_channel_memberships()?;
        self.backfill_channel_entries_from_sessions()?;
        self.migrate_channel_room_schema()?;
        Ok(())
    }

    fn migrate_channel_room_schema(&self) -> Result<()> {
        self.add_column_if_not_exists(
            "agent_conversations",
            "next_entry_sequence",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        self.add_column_if_not_exists(
            "agent_conversations",
            "room_board_json",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        self.add_column_if_not_exists(
            "agent_conversations",
            "workspace_mode",
            "TEXT NOT NULL DEFAULT 'isolated'",
        )?;
        self.add_column_if_not_exists(
            "channel_runs",
            "request_entry_id",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        self.add_column_if_not_exists(
            "channel_runs",
            "queue_position",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        self.add_column_if_not_exists(
            "channel_runs",
            "current_speaker",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        self.add_column_if_not_exists(
            "channel_runs",
            "speaker_plan_json",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        self.add_column_if_not_exists("channel_runs", "lead_at_start", "TEXT NOT NULL DEFAULT ''")?;
        self.add_column_if_not_exists(
            "channel_runs",
            "participants_json",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        self.add_column_if_not_exists("channel_runs", "outcome_json", "TEXT NOT NULL DEFAULT ''")?;
        {
            let db = self.db.lock();
            db.execute_batch(
                "
                UPDATE agent_conversations
                SET next_entry_sequence = (
                    SELECT COALESCE(MAX(sequence), 0) FROM channel_entries
                    WHERE channel_id = agent_conversations.id
                )
                WHERE next_entry_sequence = 0;

                CREATE TABLE IF NOT EXISTS channel_agent_turns (
                    id TEXT PRIMARY KEY,
                    run_id TEXT NOT NULL REFERENCES channel_runs(id) ON DELETE CASCADE,
                    agent_id TEXT NOT NULL,
                    ordinal INTEGER NOT NULL,
                    required INTEGER NOT NULL,
                    status TEXT NOT NULL,
                    started_at TEXT,
                    completed_at TEXT,
                    agent_post_id TEXT,
                    error TEXT NOT NULL DEFAULT '',
                    UNIQUE(run_id, ordinal)
                );
                CREATE INDEX IF NOT EXISTS idx_channel_agent_turns_run
                    ON channel_agent_turns(run_id, ordinal);

                CREATE TABLE IF NOT EXISTS channel_command_idempotency (
                    idempotency_key TEXT PRIMARY KEY,
                    outcome_json TEXT NOT NULL,
                    created_at TEXT NOT NULL
                );

                CREATE UNIQUE INDEX IF NOT EXISTS idx_channel_runs_one_executing
                    ON channel_runs(channel_id)
                    WHERE status IN (
                        'running', 'waiting_agent', 'waiting_workspace',
                        'waiting_approval', 'waiting_input', 'completing', 'cancelling'
                    );

                CREATE INDEX IF NOT EXISTS idx_channel_entries_channel_type_seq
                    ON channel_entries(channel_id, entry_type, sequence);

                CREATE INDEX IF NOT EXISTS idx_channel_runs_channel_status_queue
                    ON channel_runs(channel_id, status, queue_position, created_at);
                ",
            )?;
        }
        self.add_column_if_not_exists(
            "channel_agent_turns",
            "objective",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        self.add_column_if_not_exists(
            "channel_agent_turns",
            "depth",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        self.add_column_if_not_exists(
            "agent_conversations",
            "collaboration_mode",
            "TEXT NOT NULL DEFAULT 'lead'",
        )?;
        Ok(())
    }

    fn drop_agent_project_unique_if_present(&self) -> Result<()> {
        let db = self.db.lock();
        let sql: Option<String> = db
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='table' AND name='agent_conversations'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let Some(sql) = sql else {
            return Ok(());
        };
        let has_unique = sql.contains("UNIQUE(agent_id, project_id)")
            || sql.contains("UNIQUE (agent_id, project_id)");
        if !has_unique {
            return Ok(());
        }
        db.execute_batch(
            "
            PRAGMA foreign_keys=OFF;
            CREATE TABLE agent_conversations_new (
                id TEXT PRIMARY KEY,
                agent_id TEXT NOT NULL,
                project_id TEXT NOT NULL DEFAULT '',
                session_id TEXT NOT NULL UNIQUE REFERENCES sessions(id) ON DELETE CASCADE,
                title TEXT NOT NULL DEFAULT '',
                instructions TEXT NOT NULL DEFAULT '',
                unread_count INTEGER NOT NULL DEFAULT 0,
                last_read_sequence INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            INSERT INTO agent_conversations_new
                (id, agent_id, project_id, session_id, title, instructions,
                 unread_count, last_read_sequence, created_at, updated_at)
            SELECT id, agent_id, project_id, session_id,
                   COALESCE(title, ''), COALESCE(instructions, ''),
                   unread_count, COALESCE(last_read_sequence, 0), created_at, updated_at
            FROM agent_conversations;
            DROP TABLE agent_conversations;
            ALTER TABLE agent_conversations_new RENAME TO agent_conversations;
            CREATE INDEX IF NOT EXISTS idx_agent_conversations_agent
                ON agent_conversations(agent_id, updated_at);
            CREATE INDEX IF NOT EXISTS idx_agent_conversations_project
                ON agent_conversations(project_id, updated_at);
            PRAGMA foreign_key_check;
            PRAGMA foreign_keys=ON;
            ",
        )?;
        Ok(())
    }

    fn backfill_channel_memberships(&self) -> Result<()> {
        let db = self.db.lock();
        db.execute(
            "INSERT OR IGNORE INTO channel_memberships (channel_id, agent_id, role, joined_at)
             SELECT id, agent_id, 'lead', created_at FROM agent_conversations",
            [],
        )?;
        Ok(())
    }

    fn backfill_channel_entries_from_sessions(&self) -> Result<()> {
        let db = self.db.lock();
        let mut conversations =
            db.prepare("SELECT id, session_id, agent_id, created_at FROM agent_conversations")?;
        let rows = conversations
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(conversations);
        for (channel_id, session_id, lead_agent_id, fallback_created) in rows {
            let already: i64 = db.query_row(
                "SELECT COUNT(*) FROM channel_entries WHERE channel_id = ?1",
                [&channel_id],
                |row| row.get(0),
            )?;
            if already > 0 {
                continue;
            }
            let mut messages = db.prepare(
                "SELECT role, content, created_at FROM session_messages
                 WHERE session_id = ?1 AND role IN ('user', 'assistant')
                 ORDER BY msg_index ASC",
            )?;
            let entries = messages
                .query_map([&session_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(messages);
            let mut sequence = 0i64;
            for (role, content, created_at) in entries {
                if content.trim().is_empty() {
                    continue;
                }
                sequence += 1;
                let (entry_type, author) = if role == "user" {
                    ("user_post", "user")
                } else {
                    ("agent_post", lead_agent_id.as_str())
                };
                let created = if created_at.is_empty() {
                    fallback_created.clone()
                } else {
                    created_at
                };
                let payload = serde_json::json!({ "text": content }).to_string();
                db.execute(
                    "INSERT OR IGNORE INTO channel_entries
                     (id, channel_id, run_id, entry_type, author, payload, sequence, created_at, updated_at)
                     VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6, ?7, ?7)",
                    rusqlite::params![
                        uuid::Uuid::new_v4().to_string(),
                        channel_id,
                        entry_type,
                        author,
                        payload,
                        sequence,
                        created
                    ],
                )?;
            }
        }
        Ok(())
    }

    /// Idempotently add a column to an existing table.
    ///
    /// Uses `PRAGMA table_info` to check whether the column already exists
    /// before issuing `ALTER TABLE ... ADD COLUMN`, avoiding the
    /// "duplicate column name" error on re-runs.
    pub fn add_column_if_not_exists(
        &self,
        table: &str,
        column: &str,
        definition: &str,
    ) -> Result<()> {
        let db = self.db.lock();
        let mut stmt = db.prepare(&format!("PRAGMA table_info({})", table))?;
        let existing: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .filter_map(|r| r.ok())
            .collect();
        if !existing.iter().any(|c| c == column) {
            db.execute(
                &format!("ALTER TABLE {} ADD COLUMN {} {}", table, column, definition),
                [],
            )
            .with_context(|| format!("failed to add column {} to table {}", column, table))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheme_b_migration_preserves_existing_session_messages() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("legacy.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE sessions (
                    id TEXT PRIMARY KEY,
                    title TEXT NOT NULL DEFAULT 'Untitled',
                    summary TEXT NOT NULL DEFAULT '',
                    start_time TEXT NOT NULL,
                    end_time TEXT,
                    message_count INTEGER DEFAULT 0,
                    prompt_count INTEGER DEFAULT 0,
                    cwd TEXT DEFAULT '',
                    model_used TEXT DEFAULT '',
                    tags TEXT DEFAULT '[]',
                    archived INTEGER DEFAULT 0,
                    parent_session_id TEXT DEFAULT '',
                    session_type TEXT DEFAULT 'main',
                    project_id TEXT DEFAULT '',
                    process_time_ms INTEGER DEFAULT 0,
                    thought_time_ms INTEGER DEFAULT 0,
                    mode TEXT NOT NULL DEFAULT 'build',
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE TABLE session_messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    session_id TEXT NOT NULL,
                    msg_index INTEGER NOT NULL,
                    role TEXT NOT NULL,
                    content TEXT DEFAULT '',
                    tool_calls TEXT DEFAULT '[]',
                    tool_call_id TEXT DEFAULT '',
                    name TEXT DEFAULT '',
                    created_at TEXT NOT NULL,
                    UNIQUE(session_id, msg_index)
                );
                INSERT INTO sessions (id, title, start_time, created_at, updated_at)
                VALUES ('s1', 'legacy', 'now', 'now', 'now');
                INSERT INTO session_messages (session_id, msg_index, role, content, created_at)
                VALUES ('s1', 0, 'user', 'hello', 'now');
                "#,
            )
            .unwrap();
        }

        let _storage = Storage::new(db_path.to_str().unwrap()).unwrap();
        let conn = Connection::open(&db_path).unwrap();
        let content: String = conn
            .query_row(
                "SELECT content FROM session_messages WHERE session_id = 's1' AND msg_index = 0",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let has_metadata: bool = conn
            .query_row(
                "SELECT 1 FROM pragma_table_info('session_messages') WHERE name = 'metadata'",
                [],
                |_| Ok(true),
            )
            .unwrap_or(false);

        assert_eq!(content, "hello");
        assert!(has_metadata);
    }

    #[test]
    fn storage_stamps_user_version_and_maintain_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("versioned.db");
        let storage = Storage::new(db_path.to_str().unwrap()).unwrap();
        let version: i64 = storage
            .conn()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, CURRENT_SCHEMA_VERSION);
        storage.maintain().unwrap();
        drop(storage);

        // Re-opening hits the fast path and retains schema integrity.
        let reopened = Storage::new(db_path.to_str().unwrap()).unwrap();
        let version2: i64 = reopened
            .conn()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version2, CURRENT_SCHEMA_VERSION);
    }

    #[test]
    fn wal_read_pool_allows_concurrent_reads_while_writer_lock_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("wal_pool.db");
        let storage = Storage::new(db_path.to_str().unwrap()).unwrap();
        assert_eq!(storage.readers.len(), READ_POOL_SIZE);

        // Hold the primary writer mutex — read_conn() must still succeed without blocking!
        let _writer_guard = storage.conn();
        let reader_guard = storage.read_conn();
        let version: i64 = reader_guard
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, CURRENT_SCHEMA_VERSION);
        // Reader enforces PRAGMA query_only=ON.
        assert!(
            reader_guard
                .execute(
                    "INSERT INTO memory_blocks (id, label, content, created_at, updated_at) \
                     VALUES ('x', 'x', 'x', 'now', 'now')",
                    [],
                )
                .is_err(),
            "read_conn must reject writes"
        );
    }

    #[test]
    fn schema_v3_indexes_eliminate_redundant_index_and_cover_hot_queries() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("v3_indexes.db");
        let storage = Storage::new(db_path.to_str().unwrap()).unwrap();
        let db = storage.read_conn();

        let redundant_exists: bool = db
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type='index' AND name='idx_session_msgs'",
                [],
                |_| Ok(true),
            )
            .unwrap_or(false);
        assert!(!redundant_exists);

        let plan_project: String = db
            .query_row(
                "EXPLAIN QUERY PLAN SELECT id FROM sessions \
                 WHERE project_id = 'p1' AND archived = 0 AND session_type = 'main' \
                 ORDER BY updated_at DESC LIMIT 100",
                [],
                |r| r.get(3),
            )
            .unwrap();
        assert!(
            plan_project.contains("idx_sessions_project_list"),
            "expected idx_sessions_project_list in plan: {plan_project}"
        );

        let plan_recall: String = db
            .query_row(
                "EXPLAIN QUERY PLAN SELECT rowid FROM recall_memory \
                 WHERE session_id = 's1' ORDER BY created_at DESC LIMIT 100",
                [],
                |r| r.get(3),
            )
            .unwrap();
        assert!(
            plan_recall.contains("idx_recall_session_created"),
            "expected idx_recall_session_created in plan: {plan_recall}"
        );
    }

    #[test]
    fn schema_v4_migrates_existing_v3_channel_tables() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("legacy_v3.db");
        {
            // Create a full DB, then strip the v4 columns and downgrade user_version to 3
            // to simulate an authentic pre-v4 user database.
            let initial = Storage::new(db_path.to_str().unwrap()).unwrap();
            initial
                .conn()
                .execute_batch(
                    "ALTER TABLE agent_conversations DROP COLUMN collaboration_mode;
                     ALTER TABLE channel_agent_turns DROP COLUMN depth;
                     PRAGMA user_version = 3;",
                )
                .unwrap();
        }

        let storage = Storage::new(db_path.to_str().unwrap()).unwrap();
        let db = storage.read_conn();
        let version: i64 = db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, CURRENT_SCHEMA_VERSION);

        let conv_cols: Vec<String> = db
            .prepare("PRAGMA table_info(agent_conversations)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert!(conv_cols.iter().any(|c| c == "collaboration_mode"));
        assert!(conv_cols.iter().any(|c| c == "workspace_mode"));

        let turn_cols: Vec<String> = db
            .prepare("PRAGMA table_info(channel_agent_turns)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert!(turn_cols.iter().any(|c| c == "depth"));
        assert!(turn_cols.iter().any(|c| c == "objective"));
    }
}
