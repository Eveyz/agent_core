use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use parking_lot::Mutex;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    agent_registry::{self, AgentDef},
    memory::storage::Storage,
    permission::PermissionConfig,
};

use super::{
    custom_agent::{CUSTOM_AGENT_ACTIVITY_KIND, FrozenCustomAgentConfig},
    legacy::classify_agent_effect,
    mention::intersect_permission_ceiling,
    model::{
        BranchGuard, EffectPolicy, NodeKey, NodeKind, NodeSpec, ResourceClaim, RetryPolicy,
        RunScope, ValueExpr, WorkflowEventKind, WorkflowPolicy, WorkflowRevisionId, WorkflowSpec,
    },
    reducer::validate_spec,
    store::WorkflowStore,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftStepKind {
    #[default]
    Agent,
    Router,
    Approval,
    Loop,
    Output,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowDraftSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_input_schema")]
    pub input_schema: Value,
    pub steps: Vec<DraftStep>,
    #[serde(default = "default_null_value_expr")]
    pub result: ValueExpr,
    #[serde(default)]
    pub policy: WorkflowPolicy,
    #[serde(default = "default_trust_mode")]
    pub trust_mode: String,
    #[serde(default = "default_ui_layout")]
    pub ui_layout: Value,
}

fn default_null_value_expr() -> ValueExpr {
    ValueExpr::Literal { value: Value::Null }
}

fn default_trust_mode() -> String {
    "inherit".to_string()
}

fn default_ui_layout() -> Value {
    Value::Object(serde_json::Map::new())
}

impl Default for WorkflowDraftSpec {
    fn default() -> Self {
        Self {
            name: "Untitled Workflow".to_string(),
            description: String::new(),
            input_schema: default_input_schema(),
            steps: Vec::new(),
            result: default_null_value_expr(),
            policy: WorkflowPolicy::default(),
            trust_mode: default_trust_mode(),
            ui_layout: default_ui_layout(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftStep {
    pub key: NodeKey,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub kind: DraftStepKind,
    #[serde(default)]
    pub agent: Option<AgentBinding>,
    #[serde(default)]
    pub instruction: String,
    #[serde(default)]
    pub output_key: String,
    #[serde(default)]
    pub model_override: String,
    #[serde(default)]
    pub max_iterations_override: Option<usize>,
    #[serde(default)]
    pub output_schema: Option<Value>,
    /// `Some(true)` forces an exclusive workspace lock; `Some(false)` allows full
    /// parallelism; `None` uses automatic tool-based classification.
    #[serde(default)]
    pub exclusive_workspace: Option<bool>,
    #[serde(default = "default_step_config")]
    pub config: Value,
    #[serde(default)]
    pub inputs: BTreeMap<String, ValueExpr>,
    #[serde(default)]
    pub after: Vec<NodeKey>,
    #[serde(default)]
    pub when: Option<BranchGuard>,
    #[serde(default)]
    pub retry: RetryPolicy,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

fn default_step_config() -> Value {
    Value::Object(serde_json::Map::new())
}

impl Default for DraftStep {
    fn default() -> Self {
        Self {
            key: NodeKey::from("step"),
            label: String::new(),
            kind: DraftStepKind::Agent,
            agent: None,
            instruction: String::new(),
            output_key: String::new(),
            model_override: String::new(),
            max_iterations_override: None,
            output_schema: None,
            exclusive_workspace: None,
            config: default_step_config(),
            inputs: BTreeMap::new(),
            after: Vec::new(),
            when: None,
            retry: RetryPolicy::default(),
            timeout_ms: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentBinding {
    Saved {
        agent_id: String,
        #[serde(default)]
        revision_id: String,
    },
    Inline {
        blueprint: InlineAgentBlueprint,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InlineAgentBlueprint {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub system_prompt: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default = "default_permission_mode")]
    pub permission_mode: String,
    #[serde(default = "default_max_iterations")]
    pub max_iterations: usize,
    #[serde(default = "default_max_context_tokens")]
    pub max_context_tokens: usize,
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub color: String,
}

fn default_permission_mode() -> String {
    "standard".to_string()
}

fn default_input_schema() -> Value {
    Value::Object(serde_json::Map::new())
}

fn default_max_iterations() -> usize {
    50
}

fn default_max_context_tokens() -> usize {
    32_000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyWorkflowDraft {
    pub request_id: String,
    #[serde(default)]
    pub draft_id: Option<String>,
    #[serde(default)]
    pub expected_version: Option<u64>,
    pub workflow: WorkflowDraftSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkflowScope {
    Session {
        session_id: String,
    },
    Project {
        project_id: String,
        workspace: String,
    },
    User,
}

impl Default for WorkflowScope {
    fn default() -> Self {
        Self::User
    }
}

impl WorkflowScope {
    fn columns(&self) -> (&'static str, String, String, String) {
        match self {
            Self::Session { session_id } => (
                "session",
                session_id.clone(),
                String::new(),
                session_id.clone(),
            ),
            Self::Project {
                project_id,
                workspace,
            } => (
                "project",
                project_id.clone(),
                workspace.clone(),
                String::new(),
            ),
            Self::User => ("user", String::new(), String::new(), String::new()),
        }
    }

    fn from_columns(kind: String, id: String, workspace: String, owner: String) -> Self {
        match kind.as_str() {
            "session" => Self::Session {
                session_id: if owner.is_empty() { id } else { owner },
            },
            "project" => Self::Project {
                project_id: id,
                workspace,
            },
            _ => Self::User,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowLifecycle {
    Transient,
    Draft,
    Published,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowSourceKind {
    Runtime,
    Legacy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowDraftReceipt {
    pub workflow_id: String,
    pub draft_id: String,
    pub version: u64,
    pub status: String,
    pub program_hash: String,
    pub updated_at: String,
    #[serde(default)]
    pub scope: WorkflowScope,
    #[serde(default = "default_draft_lifecycle")]
    pub lifecycle: WorkflowLifecycle,
}

fn default_draft_lifecycle() -> WorkflowLifecycle {
    WorkflowLifecycle::Draft
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowDraftRecord {
    pub receipt: WorkflowDraftReceipt,
    pub workflow: WorkflowDraftSpec,
    pub compiled: WorkflowSpec,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishWorkflowDraft {
    pub request_id: String,
    pub draft_id: String,
    pub expected_version: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveWorkflowDraft {
    pub request_id: String,
    pub draft_id: String,
    pub expected_version: u64,
    pub scope: WorkflowScope,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishedWorkflowReceipt {
    pub workflow_id: String,
    pub draft_id: String,
    pub draft_version: u64,
    pub revision_id: WorkflowRevisionId,
    pub revision_number: u64,
    pub program_hash: String,
    pub published_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowLibraryEntry {
    pub workflow_id: String,
    pub name: String,
    pub description: String,
    pub scope: WorkflowScope,
    pub lifecycle: WorkflowLifecycle,
    pub source_kind: WorkflowSourceKind,
    pub draft_id: String,
    pub draft_version: u64,
    pub draft_status: String,
    pub program_hash: String,
    #[serde(default)]
    pub latest_revision: Option<PublishedWorkflowReceipt>,
    pub updated_at: String,
    /// Number of steps in the workflow (computed directly in SQL when `include_workflow` is false
    /// so listing the library avoids loading or parsing full workflow JSON blobs).
    #[serde(default)]
    pub step_count: usize,
    #[serde(default)]
    pub workflow: Option<WorkflowDraftSpec>,
    /// The executable DAG compiled from the editable draft. Imported canvas
    /// workflows do not have authoring steps, so viewers must use this program
    /// instead of assuming `workflow.steps` is always populated.
    #[serde(default)]
    pub program: Option<WorkflowSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowRuntimeRunSummary {
    pub run_id: String,
    pub status: String,
    pub trigger: String,
    pub created_at: String,
    pub updated_at: String,
    pub failed_nodes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectWorkflowPackage {
    schema_version: u32,
    definition: WorkflowLibraryEntry,
    draft: WorkflowDraftSpec,
    #[serde(default)]
    program: Option<WorkflowSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectWorkflowRevision {
    schema_version: u32,
    receipt: PublishedWorkflowReceipt,
    program: WorkflowSpec,
}

type ProjectDirFingerprint = Vec<(PathBuf, u64, Option<SystemTime>)>;

#[derive(Clone)]
pub struct WorkflowAuthoringService {
    storage: Storage,
    revision_store: Arc<dyn WorkflowStore>,
    legacy_migrated: Arc<AtomicBool>,
    project_sync_fingerprints: Arc<Mutex<HashMap<String, ProjectDirFingerprint>>>,
}

impl WorkflowAuthoringService {
    pub fn new(storage: Storage, revision_store: Arc<dyn WorkflowStore>) -> Result<Self> {
        {
            let conn = storage.conn();
            conn.execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS workflow_authoring_definitions (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    description TEXT NOT NULL,
                    lifecycle TEXT NOT NULL DEFAULT 'draft',
                    scope_kind TEXT NOT NULL DEFAULT 'user',
                    scope_id TEXT NOT NULL DEFAULT '',
                    workspace TEXT NOT NULL DEFAULT '',
                    owner_session_id TEXT NOT NULL DEFAULT '',
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS workflow_authoring_drafts (
                    id TEXT PRIMARY KEY,
                    workflow_id TEXT NOT NULL,
                    version INTEGER NOT NULL,
                    status TEXT NOT NULL,
                    draft_spec TEXT NOT NULL,
                    compiled_spec TEXT NOT NULL,
                    program_hash TEXT NOT NULL,
                    step_count INTEGER NOT NULL DEFAULT 0,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    FOREIGN KEY (workflow_id) REFERENCES workflow_authoring_definitions(id)
                        ON DELETE RESTRICT
                );

                CREATE INDEX IF NOT EXISTS idx_workflow_authoring_drafts_workflow
                    ON workflow_authoring_drafts(workflow_id);

                CREATE INDEX IF NOT EXISTS idx_workflow_authoring_drafts_workflow_updated
                    ON workflow_authoring_drafts(workflow_id, updated_at DESC);

                CREATE INDEX IF NOT EXISTS idx_workflow_authoring_definitions_scope
                    ON workflow_authoring_definitions(scope_kind, scope_id, lifecycle, updated_at DESC);

                CREATE TABLE IF NOT EXISTS workflow_authoring_revisions (
                    revision_id TEXT PRIMARY KEY,
                    workflow_id TEXT NOT NULL,
                    revision_number INTEGER NOT NULL,
                    draft_id TEXT NOT NULL,
                    draft_version INTEGER NOT NULL,
                    program_hash TEXT NOT NULL,
                    published_at TEXT NOT NULL,
                    UNIQUE(workflow_id, revision_number),
                    FOREIGN KEY (workflow_id) REFERENCES workflow_authoring_definitions(id)
                        ON DELETE RESTRICT,
                    FOREIGN KEY (draft_id) REFERENCES workflow_authoring_drafts(id)
                        ON DELETE RESTRICT
                );

                CREATE TABLE IF NOT EXISTS workflow_authoring_requests (
                    request_id TEXT PRIMARY KEY,
                    operation TEXT NOT NULL,
                    response TEXT NOT NULL,
                    created_at TEXT NOT NULL
                );
                "#,
            )
            .context("failed to initialize workflow authoring tables")?;
            ensure_column(
                &conn,
                "workflow_authoring_definitions",
                "lifecycle",
                "TEXT NOT NULL DEFAULT 'draft'",
            )?;
            ensure_column(
                &conn,
                "workflow_authoring_definitions",
                "scope_kind",
                "TEXT NOT NULL DEFAULT 'user'",
            )?;
            ensure_column(
                &conn,
                "workflow_authoring_definitions",
                "scope_id",
                "TEXT NOT NULL DEFAULT ''",
            )?;
            ensure_column(
                &conn,
                "workflow_authoring_definitions",
                "workspace",
                "TEXT NOT NULL DEFAULT ''",
            )?;
            ensure_column(
                &conn,
                "workflow_authoring_definitions",
                "owner_session_id",
                "TEXT NOT NULL DEFAULT ''",
            )?;
            ensure_column(
                &conn,
                "workflow_authoring_drafts",
                "step_count",
                "INTEGER NOT NULL DEFAULT 0",
            )?;
            conn.execute_batch(
                r#"
                CREATE INDEX IF NOT EXISTS idx_workflow_authoring_drafts_meta
                    ON workflow_authoring_drafts(
                        workflow_id, updated_at DESC, id, version, status, program_hash, step_count
                    );
                "#,
            )?;
            conn.execute(
                r#"
                UPDATE workflow_authoring_drafts
                SET step_count = COALESCE(
                    NULLIF(json_array_length(draft_spec, '$.steps'), 0),
                    json_array_length(compiled_spec, '$.nodes'),
                    0
                )
                WHERE step_count = 0
                  AND (draft_spec LIKE '%"steps":[{%' OR compiled_spec LIKE '%"nodes":[{%')
                "#,
                [],
            )?;
            conn.execute(
                r#"
                UPDATE workflow_authoring_definitions
                SET lifecycle = 'published'
                WHERE EXISTS (
                    SELECT 1 FROM workflow_authoring_revisions r
                    WHERE r.workflow_id = workflow_authoring_definitions.id
                )
                "#,
                [],
            )?;
        }
        Ok(Self {
            storage,
            revision_store,
            legacy_migrated: Arc::new(AtomicBool::new(false)),
            project_sync_fingerprints: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    fn invalidate_project_sync_fingerprint(&self, workspace: &str) {
        self.project_sync_fingerprints.lock().remove(workspace);
    }

    pub fn list_agents(&self) -> Result<Vec<AgentDef>> {
        agent_registry::list(&self.storage)
    }

    pub fn list_drafts(&self) -> Result<Vec<WorkflowDraftReceipt>> {
        let conn = self.storage.read_conn();
        let mut statement = conn.prepare_cached(
            r#"
            SELECT d.workflow_id, d.id, d.version, d.status, d.program_hash, d.updated_at,
                   f.scope_kind, f.scope_id, f.workspace, f.owner_session_id, f.lifecycle
            FROM workflow_authoring_drafts d
            JOIN workflow_authoring_definitions f ON f.id = d.workflow_id
            ORDER BY d.updated_at DESC
            "#,
        )?;
        let rows = statement.query_map([], |row| {
            Ok(WorkflowDraftReceipt {
                workflow_id: row.get(0)?,
                draft_id: row.get(1)?,
                version: row.get::<_, i64>(2)? as u64,
                status: row.get(3)?,
                program_hash: row.get(4)?,
                updated_at: row.get(5)?,
                scope: WorkflowScope::from_columns(
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                ),
                lifecycle: lifecycle_from_str(&row.get::<_, String>(10)?),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn list_revisions(&self) -> Result<Vec<PublishedWorkflowReceipt>> {
        let conn = self.storage.read_conn();
        let mut statement = conn.prepare_cached(
            r#"
            SELECT workflow_id, draft_id, draft_version, revision_id,
                   revision_number, program_hash, published_at
            FROM workflow_authoring_revisions
            ORDER BY published_at DESC, revision_number DESC
            "#,
        )?;
        let rows = statement.query_map([], |row| {
            Ok(PublishedWorkflowReceipt {
                workflow_id: row.get(0)?,
                draft_id: row.get(1)?,
                draft_version: row.get::<_, i64>(2)? as u64,
                revision_id: WorkflowRevisionId(row.get(3)?),
                revision_number: row.get::<_, i64>(4)? as u64,
                program_hash: row.get(5)?,
                published_at: row.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn revisions_for_workflow(
        &self,
        workflow_id: &str,
    ) -> Result<Vec<PublishedWorkflowReceipt>> {
        let conn = self.storage.read_conn();
        let mut statement = conn.prepare_cached(
            r#"
            SELECT workflow_id, draft_id, draft_version, revision_id,
                   revision_number, program_hash, published_at
            FROM workflow_authoring_revisions
            WHERE workflow_id = ?1
            ORDER BY published_at DESC, revision_number DESC
            "#,
        )?;
        let rows = statement.query_map(params![workflow_id], |row| {
            Ok(PublishedWorkflowReceipt {
                workflow_id: row.get(0)?,
                draft_id: row.get(1)?,
                draft_version: row.get::<_, i64>(2)? as u64,
                revision_id: WorkflowRevisionId(row.get(3)?),
                revision_number: row.get::<_, i64>(4)? as u64,
                program_hash: row.get(5)?,
                published_at: row.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn runtime_history(
        &self,
        workflow_id: &str,
        limit: usize,
    ) -> Result<Vec<WorkflowRuntimeRunSummary>> {
        let conn = self.storage.read_conn();
        let mut statement = conn.prepare_cached(
            r#"
            SELECT r.id, r.status, r.scope, r.created_at, r.updated_at
            FROM durable_workflow_runs r
            WHERE r.program_hash IN (
                SELECT program_hash FROM workflow_authoring_revisions WHERE workflow_id = ?1
            )
               OR r.program_hash IN (
                SELECT program_hash FROM workflow_authoring_drafts WHERE workflow_id = ?1
                AND program_hash != ''
            )
               OR json_extract(r.scope, '$.continuation_key') = ?1
            ORDER BY r.updated_at DESC
            LIMIT ?2
            "#,
        )?;
        let run_rows = statement
            .query_map(params![workflow_id, limit as i64], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        // Single batched SQL query filtering only failed/attention events directly in SQLite
        // instead of N per-run full history deserializations.
        let mut failed_by_run: HashMap<String, Vec<String>> = HashMap::new();
        if !run_rows.is_empty() {
            let placeholders = std::iter::repeat_n("?", run_rows.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT run_id, json_extract(event, '$.node') \
                 FROM durable_workflow_events \
                 WHERE run_id IN ({placeholders}) \
                   AND json_extract(event, '$.type') IN ('node_failed', 'node_needs_attention') \
                 ORDER BY run_id, sequence"
            );
            let mut event_stmt = conn.prepare(&sql)?;
            let params_vec: Vec<&dyn rusqlite::ToSql> = run_rows
                .iter()
                .map(|row| &row.0 as &dyn rusqlite::ToSql)
                .collect();
            let event_rows = event_stmt.query_map(params_vec.as_slice(), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })?;
            for row in event_rows {
                let (run_id, node) = row?;
                if let Some(node) = node {
                    failed_by_run.entry(run_id).or_default().push(node);
                }
            }
        }

        let mut result = Vec::with_capacity(run_rows.len());
        for (run_id, status, scope_json, created_at, updated_at) in run_rows {
            let scope: RunScope = serde_json::from_str(&scope_json).unwrap_or_default();
            let failed_nodes = failed_by_run.remove(&run_id).unwrap_or_default();
            result.push(WorkflowRuntimeRunSummary {
                run_id,
                status,
                trigger: scope.trigger,
                created_at,
                updated_at,
                failed_nodes,
            });
        }
        Ok(result)
    }

    /// Run history for workflows authored in the legacy canvas and executed by
    /// the durable runtime. Canvas runs are correlated through RunScope rather
    /// than the obsolete `workflow_runs` table.
    pub fn runtime_history_for_continuation_key(
        &self,
        continuation_key: &str,
        limit: usize,
    ) -> Result<Vec<WorkflowRuntimeRunSummary>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.storage.conn();
        let mut statement = conn.prepare(
            r#"
            SELECT id, status, scope, created_at, updated_at
            FROM durable_workflow_runs
            ORDER BY updated_at DESC
            "#,
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?;
        let mut result = Vec::new();
        for row in rows {
            let (run_id, status, scope_json, created_at, updated_at) = row?;
            let scope: RunScope = serde_json::from_str(&scope_json).unwrap_or_default();
            if scope.continuation_key != continuation_key {
                continue;
            }
            let mut event_statement = conn.prepare(
                "SELECT event FROM durable_workflow_events WHERE run_id = ?1 ORDER BY sequence",
            )?;
            let events =
                event_statement.query_map(params![run_id], |row| row.get::<_, String>(0))?;
            let failed_nodes = events
                .filter_map(|event| event.ok())
                .filter_map(|event| serde_json::from_str::<WorkflowEventKind>(&event).ok())
                .filter_map(|event| match event {
                    WorkflowEventKind::NodeFailed { node, .. }
                    | WorkflowEventKind::NodeNeedsAttention { node, .. } => Some(node.0),
                    _ => None,
                })
                .collect();
            result.push(WorkflowRuntimeRunSummary {
                run_id,
                status,
                trigger: scope.trigger,
                created_at,
                updated_at,
                failed_nodes,
            });
            if result.len() >= limit {
                break;
            }
        }
        Ok(result)
    }

    pub fn apply_draft(
        &self,
        request: ApplyWorkflowDraft,
        caller_permission: &PermissionConfig,
    ) -> Result<WorkflowDraftReceipt> {
        self.apply_draft_in_scope(request, caller_permission, WorkflowScope::User)
    }

    pub fn apply_draft_in_scope(
        &self,
        request: ApplyWorkflowDraft,
        caller_permission: &PermissionConfig,
        initial_scope: WorkflowScope,
    ) -> Result<WorkflowDraftReceipt> {
        ensure_request_id(&request.request_id)?;
        if let Some(receipt) = self.load_idempotent_response(&request.request_id, "apply_draft")? {
            return serde_json::from_str(&receipt).context("invalid stored draft receipt");
        }
        let compiled = self.compile(&request.workflow, caller_permission)?;
        let compiled_json = serde_json::to_string(&compiled)?;
        let program_hash = hash_json(&compiled)?;
        let draft_json = serde_json::to_string(&request.workflow)?;
        let now = Utc::now().to_rfc3339();
        let mut conn = self.storage.conn();
        let transaction = conn.transaction()?;

        let (workflow_id, draft_id, version, scope, lifecycle) =
            if let Some(draft_id) = request.draft_id {
                let existing = transaction
                    .query_row(
                        r#"
                    SELECT d.workflow_id, d.version, f.scope_kind, f.scope_id,
                           f.workspace, f.owner_session_id, f.lifecycle, d.status
                    FROM workflow_authoring_drafts d
                    JOIN workflow_authoring_definitions f ON f.id = d.workflow_id
                    WHERE d.id = ?1
                    "#,
                        params![draft_id],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, i64>(1)? as u64,
                                WorkflowScope::from_columns(
                                    row.get(2)?,
                                    row.get(3)?,
                                    row.get(4)?,
                                    row.get(5)?,
                                ),
                                row.get::<_, String>(6)?,
                                row.get::<_, String>(7)?,
                            ))
                        },
                    )
                    .optional()?
                    .ok_or_else(|| anyhow::anyhow!("workflow draft not found: {draft_id}"))?;
                let expected = request.expected_version.ok_or_else(|| {
                    anyhow::anyhow!("expected_version is required when updating a workflow draft")
                })?;
                if existing.1 != expected {
                    bail!(
                        "workflow draft version conflict: expected {}, actual {}",
                        expected,
                        existing.1
                    );
                }
                let step_count = request.workflow.steps.len() as i64;
                let (draft_id, next_version) = if existing.4 == "published" {
                    let derived_draft_id = uuid::Uuid::new_v4().to_string();
                    transaction.execute(
                        r#"
                    INSERT INTO workflow_authoring_drafts
                        (id, workflow_id, version, status, draft_spec, compiled_spec,
                         program_hash, step_count, created_at, updated_at)
                    VALUES (?1, ?2, 1, 'valid', ?3, ?4, ?5, ?6, ?7, ?7)
                    "#,
                        params![
                            derived_draft_id,
                            existing.0,
                            draft_json,
                            compiled_json,
                            program_hash,
                            step_count,
                            now,
                        ],
                    )?;
                    (derived_draft_id, 1)
                } else {
                    let next_version = existing.1 + 1;
                    transaction.execute(
                        r#"
                    UPDATE workflow_authoring_drafts
                    SET version = ?2, status = 'valid', draft_spec = ?3,
                        compiled_spec = ?4, program_hash = ?5, step_count = ?6, updated_at = ?7
                    WHERE id = ?1
                    "#,
                        params![
                            draft_id,
                            next_version as i64,
                            draft_json,
                            compiled_json,
                            program_hash,
                            step_count,
                            now,
                        ],
                    )?;
                    (draft_id, next_version)
                };
                transaction.execute(
                    r#"
                UPDATE workflow_authoring_definitions
                SET name = ?2, description = ?3, updated_at = ?4
                WHERE id = ?1
                "#,
                    params![
                        existing.0,
                        request.workflow.name,
                        request.workflow.description,
                        now,
                    ],
                )?;
                (
                    existing.0,
                    draft_id,
                    next_version,
                    existing.2,
                    lifecycle_from_str(&existing.3),
                )
            } else {
                if request.expected_version.is_some() {
                    bail!("expected_version must be omitted when creating a workflow draft");
                }
                let workflow_id = uuid::Uuid::new_v4().to_string();
                let draft_id = uuid::Uuid::new_v4().to_string();
                let (scope_kind, scope_id, workspace, owner_session_id) = initial_scope.columns();
                let lifecycle = if matches!(initial_scope, WorkflowScope::Session { .. }) {
                    WorkflowLifecycle::Transient
                } else {
                    WorkflowLifecycle::Draft
                };
                transaction.execute(
                    r#"
                INSERT INTO workflow_authoring_definitions
                    (id, name, description, lifecycle, scope_kind, scope_id,
                     workspace, owner_session_id, created_at, updated_at)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)
                "#,
                    params![
                        workflow_id,
                        request.workflow.name,
                        request.workflow.description,
                        lifecycle_as_str(lifecycle),
                        scope_kind,
                        scope_id,
                        workspace,
                        owner_session_id,
                        now,
                    ],
                )?;
                let step_count = request.workflow.steps.len() as i64;
                transaction.execute(
                    r#"
                INSERT INTO workflow_authoring_drafts
                    (id, workflow_id, version, status, draft_spec, compiled_spec,
                     program_hash, step_count, created_at, updated_at)
                VALUES (?1, ?2, 1, 'valid', ?3, ?4, ?5, ?6, ?7, ?7)
                "#,
                    params![
                        draft_id,
                        workflow_id,
                        draft_json,
                        compiled_json,
                        program_hash,
                        step_count,
                        now,
                    ],
                )?;
                (workflow_id, draft_id, 1, initial_scope, lifecycle)
            };

        let receipt = WorkflowDraftReceipt {
            workflow_id,
            draft_id,
            version,
            status: "valid".to_string(),
            program_hash,
            updated_at: now.clone(),
            scope,
            lifecycle,
        };
        transaction.execute(
            r#"
            INSERT INTO workflow_authoring_requests
                (request_id, operation, response, created_at)
            VALUES (?1, 'apply_draft', ?2, ?3)
            "#,
            params![request.request_id, serde_json::to_string(&receipt)?, now],
        )?;
        transaction.commit()?;
        Ok(receipt)
    }

    pub fn get_draft(&self, draft_id: &str) -> Result<WorkflowDraftRecord> {
        let conn = self.storage.read_conn();
        let mut stmt = conn.prepare_cached(
            r#"
            SELECT d.workflow_id, d.id, d.version, d.status, d.program_hash, d.updated_at,
                   d.draft_spec, d.compiled_spec, f.scope_kind, f.scope_id, f.workspace,
                   f.owner_session_id, f.lifecycle
            FROM workflow_authoring_drafts d
            JOIN workflow_authoring_definitions f ON f.id = d.workflow_id
            WHERE d.id = ?1
            "#,
        )?;
        let row = stmt
            .query_row(params![draft_id], |row| {
                Ok((
                    WorkflowDraftReceipt {
                        workflow_id: row.get(0)?,
                        draft_id: row.get(1)?,
                        version: row.get::<_, i64>(2)? as u64,
                        status: row.get(3)?,
                        program_hash: row.get(4)?,
                        updated_at: row.get(5)?,
                        scope: WorkflowScope::from_columns(
                            row.get(8)?,
                            row.get(9)?,
                            row.get(10)?,
                            row.get(11)?,
                        ),
                        lifecycle: lifecycle_from_str(&row.get::<_, String>(12)?),
                    },
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                ))
            })
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("workflow draft not found: {draft_id}"))?;
        Ok(WorkflowDraftRecord {
            receipt: row.0,
            workflow: serde_json::from_str(&row.1).context("invalid stored workflow draft")?,
            compiled: serde_json::from_str(&row.2)
                .context("invalid stored compiled workflow draft")?,
        })
    }

    pub fn save_draft(&self, request: SaveWorkflowDraft) -> Result<WorkflowDraftReceipt> {
        ensure_request_id(&request.request_id)?;
        if let Some(receipt) = self.load_idempotent_response(&request.request_id, "save_draft")? {
            return serde_json::from_str(&receipt).context("invalid stored save receipt");
        }
        if matches!(request.scope, WorkflowScope::Session { .. }) {
            bail!("saving a workflow requires project or user scope");
        }
        let draft = self.get_draft(&request.draft_id)?;
        if draft.receipt.version != request.expected_version {
            bail!(
                "workflow draft version conflict: expected {}, actual {}",
                request.expected_version,
                draft.receipt.version
            );
        }
        let (scope_kind, scope_id, workspace, owner_session_id) = request.scope.columns();
        let now = Utc::now().to_rfc3339();
        let mut conn = self.storage.conn();
        let transaction = conn.transaction()?;
        transaction.execute(
            r#"
            UPDATE workflow_authoring_definitions
            SET lifecycle = 'draft', scope_kind = ?2, scope_id = ?3, workspace = ?4,
                owner_session_id = ?5, updated_at = ?6
            WHERE id = ?1
            "#,
            params![
                draft.receipt.workflow_id,
                scope_kind,
                scope_id,
                workspace,
                owner_session_id,
                now,
            ],
        )?;
        let receipt = WorkflowDraftReceipt {
            scope: request.scope.clone(),
            lifecycle: WorkflowLifecycle::Draft,
            updated_at: now.clone(),
            ..draft.receipt
        };
        transaction.execute(
            r#"
            INSERT INTO workflow_authoring_requests
                (request_id, operation, response, created_at)
            VALUES (?1, 'save_draft', ?2, ?3)
            "#,
            params![request.request_id, serde_json::to_string(&receipt)?, now],
        )?;
        transaction.commit()?;
        drop(conn);
        if matches!(request.scope, WorkflowScope::Project { .. }) {
            self.write_project_package(&receipt.workflow_id)?;
        }
        Ok(receipt)
    }

    pub fn catalog(
        &self,
        project_id: Option<&str>,
        include_workflow: bool,
    ) -> Result<Vec<WorkflowLibraryEntry>> {
        let conn = self.storage.read_conn();
        let revisions = {
            let mut rev_stmt = conn.prepare_cached(
                r#"
                SELECT workflow_id, draft_id, draft_version, revision_id,
                       revision_number, program_hash, published_at
                FROM workflow_authoring_revisions
                ORDER BY published_at DESC, revision_number DESC
                "#,
            )?;
            let rows = rev_stmt.query_map([], |row| {
                Ok(PublishedWorkflowReceipt {
                    workflow_id: row.get(0)?,
                    draft_id: row.get(1)?,
                    draft_version: row.get::<_, i64>(2)? as u64,
                    revision_id: WorkflowRevisionId(row.get(3)?),
                    revision_number: row.get::<_, i64>(4)? as u64,
                    program_hash: row.get(5)?,
                    published_at: row.get(6)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let latest_by_workflow = revisions.into_iter().fold(
            HashMap::<String, PublishedWorkflowReceipt>::new(),
            |mut map, receipt| {
                map.entry(receipt.workflow_id.clone()).or_insert(receipt);
                map
            },
        );

        if !include_workflow {
            // Ultra-fast metadata-only path: uses a pure covering-index scan on
            // `idx_workflow_authoring_drafts_meta` so SQLite NEVER touches the main
            // `workflow_authoring_drafts` table pages or multi-MB JSON overflow chains!
            let mut draft_stmt = conn.prepare_cached(
                r#"
                SELECT workflow_id, updated_at, rowid, id, version, status, program_hash, step_count
                FROM workflow_authoring_drafts INDEXED BY idx_workflow_authoring_drafts_meta
                "#,
            )?;
            let mut latest_draft_by_wf: HashMap<
                String,
                (String, i64, String, u64, String, String, usize),
            > = HashMap::new();
            let draft_rows = draft_stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)? as u64,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, i64>(7)?.max(0) as usize,
                ))
            })?;
            for row in draft_rows {
                let (wf_id, updated_at, rowid, draft_id, version, status, program_hash, step_count) =
                    row?;
                let replace = match latest_draft_by_wf.get(&wf_id) {
                    None => true,
                    Some((prev_updated, prev_rowid, ..)) => {
                        updated_at > *prev_updated
                            || (updated_at == *prev_updated && rowid > *prev_rowid)
                    }
                };
                if replace {
                    latest_draft_by_wf.insert(
                        wf_id,
                        (
                            updated_at,
                            rowid,
                            draft_id,
                            version,
                            status,
                            program_hash,
                            step_count,
                        ),
                    );
                }
            }
            drop(draft_stmt);

            let mut def_stmt = conn.prepare_cached(
                r#"
                SELECT f.id, f.name, f.description, f.scope_kind, f.scope_id, f.workspace,
                       f.owner_session_id, f.lifecycle, f.updated_at
                FROM workflow_authoring_definitions f
                WHERE f.lifecycle != 'transient'
                  AND (f.scope_kind = 'user' OR (?1 IS NOT NULL AND f.scope_kind = 'project'
                       AND f.scope_id = ?1))
                ORDER BY f.updated_at DESC
                "#,
            )?;
            let def_rows = def_stmt.query_map(params![project_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    WorkflowScope::from_columns(row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?),
                    lifecycle_from_str(&row.get::<_, String>(7)?),
                    row.get::<_, String>(8)?,
                ))
            })?;
            let mut entries = Vec::new();
            for row in def_rows {
                let (workflow_id, name, description, scope, lifecycle, updated_at) = row?;
                let Some((_, _, draft_id, draft_version, draft_status, program_hash, step_count)) =
                    latest_draft_by_wf.remove(&workflow_id)
                else {
                    continue;
                };
                entries.push(WorkflowLibraryEntry {
                    latest_revision: latest_by_workflow.get(&workflow_id).cloned(),
                    workflow_id,
                    name,
                    description,
                    scope,
                    lifecycle,
                    source_kind: WorkflowSourceKind::Runtime,
                    updated_at,
                    draft_id,
                    draft_version,
                    draft_status,
                    program_hash,
                    step_count,
                    workflow: None,
                    program: None,
                });
            }
            return Ok(entries);
        }

        let mut statement = conn.prepare_cached(
            r#"
            SELECT f.id, f.name, f.description, f.scope_kind, f.scope_id, f.workspace,
                   f.owner_session_id, f.lifecycle, f.updated_at,
                   d.id, d.version, d.status, d.program_hash, d.draft_spec,
                   d.compiled_spec
            FROM workflow_authoring_definitions f
            JOIN workflow_authoring_drafts d ON d.workflow_id = f.id
            WHERE f.lifecycle != 'transient'
              AND d.id = (
                  SELECT d2.id FROM workflow_authoring_drafts d2
                  WHERE d2.workflow_id = f.id
                  ORDER BY d2.updated_at DESC, d2.rowid DESC
                  LIMIT 1
              )
              AND (f.scope_kind = 'user' OR (?1 IS NOT NULL AND f.scope_kind = 'project'
                   AND f.scope_id = ?1))
            ORDER BY f.updated_at DESC
            "#,
        )?;
        let rows = statement
            .query_map(params![project_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    WorkflowScope::from_columns(row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?),
                    lifecycle_from_str(&row.get::<_, String>(7)?),
                    row.get::<_, String>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, i64>(10)? as u64,
                    row.get::<_, String>(11)?,
                    row.get::<_, String>(12)?,
                    row.get::<_, String>(13)?,
                    row.get::<_, String>(14)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        drop(conn);

        let mut entries = Vec::with_capacity(rows.len());
        for row in rows {
            let (
                workflow_id,
                name,
                description,
                scope,
                lifecycle,
                updated_at,
                draft_id,
                draft_version,
                draft_status,
                program_hash,
                draft_json,
                compiled_json,
            ) = row;
            let parsed_program = serde_json::from_str::<WorkflowSpec>(&compiled_json).ok();
            let mut draft: WorkflowDraftSpec =
                serde_json::from_str(&draft_json).context("invalid stored workflow draft")?;
            if draft.steps.is_empty() {
                if let Some(program) = parsed_program.as_ref() {
                    if !program.nodes.is_empty() {
                        draft = synthesize_draft_from_program(
                            &name,
                            &description,
                            draft.input_schema.clone(),
                            program,
                        );
                    }
                }
            }
            let step_count = if !draft.steps.is_empty() {
                draft.steps.len()
            } else {
                parsed_program.as_ref().map_or(0, |p| p.nodes.len())
            };
            entries.push(WorkflowLibraryEntry {
                latest_revision: latest_by_workflow.get(&workflow_id).cloned(),
                step_count,
                workflow: Some(draft),
                program: parsed_program,
                workflow_id,
                name,
                description,
                scope,
                lifecycle,
                source_kind: WorkflowSourceKind::Runtime,
                draft_id,
                draft_version,
                draft_status,
                program_hash,
                updated_at,
            });
        }
        Ok(entries)
    }

    pub fn sync_project_library_if_changed(
        &self,
        project_id: &str,
        workspace: &str,
        caller_permission: &PermissionConfig,
    ) -> Result<usize> {
        let root = Path::new(workspace).join(".agverse").join("workflows");
        if !root.exists() {
            self.project_sync_fingerprints.lock().remove(workspace);
            return Ok(0);
        }
        let fingerprint = fingerprint_project_workflows_dir(&root)?;
        {
            let guard = self.project_sync_fingerprints.lock();
            if guard.get(workspace) == Some(&fingerprint) {
                return Ok(0);
            }
        }
        let imported = self.sync_project_library(project_id, workspace, caller_permission)?;
        self.project_sync_fingerprints
            .lock()
            .insert(workspace.to_string(), fingerprint);
        Ok(imported)
    }

    pub fn sync_project_library(
        &self,
        project_id: &str,
        workspace: &str,
        caller_permission: &PermissionConfig,
    ) -> Result<usize> {
        let root = Path::new(workspace).join(".agverse").join("workflows");
        if !root.exists() {
            return Ok(0);
        }
        let mut imported = 0;
        for child in fs::read_dir(&root)
            .with_context(|| format!("read project workflow library {}", root.display()))?
        {
            let package_path = child?.path().join("workflow.json");
            if !package_path.is_file() {
                continue;
            }
            let encoded = fs::read(&package_path)
                .with_context(|| format!("read workflow package {}", package_path.display()))?;
            let package: ProjectWorkflowPackage = serde_json::from_slice(&encoded)
                .with_context(|| format!("invalid workflow package {}", package_path.display()))?;
            if package.schema_version != 1 {
                bail!(
                    "workflow package {} uses unsupported schema version {}",
                    package_path.display(),
                    package.schema_version
                );
            }
            let compiled = if let Some(program) = package.program {
                cap_workflow_permission(program, caller_permission)?
            } else {
                self.compile(&package.draft, caller_permission)
                    .with_context(|| {
                        format!(
                            "validate project workflow '{}' from {}",
                            package.definition.name,
                            package_path.display()
                        )
                    })?
            };
            validate_spec(&compiled)?;
            let compiled_json = serde_json::to_string(&compiled)?;
            let draft_json = serde_json::to_string(&package.draft)?;
            let program_hash = hash_json(&compiled)?;
            let entry = package.definition;
            let existing_version = {
                let conn = self.storage.conn();
                conn.query_row(
                    "SELECT version FROM workflow_authoring_drafts WHERE id = ?1",
                    params![entry.draft_id],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
            };
            if existing_version.is_some_and(|version| version >= entry.draft_version as i64) {
                continue;
            }
            let now = Utc::now().to_rfc3339();
            let mut conn = self.storage.conn();
            let transaction = conn.transaction()?;
            transaction.execute(
                r#"
                INSERT INTO workflow_authoring_definitions
                    (id, name, description, lifecycle, scope_kind, scope_id, workspace,
                     owner_session_id, created_at, updated_at)
                VALUES (?1, ?2, ?3, ?4, 'project', ?5, ?6, '', ?7, ?7)
                ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    description = excluded.description,
                    lifecycle = excluded.lifecycle,
                    scope_kind = 'project',
                    scope_id = excluded.scope_id,
                    workspace = excluded.workspace,
                    updated_at = excluded.updated_at
                "#,
                params![
                    entry.workflow_id,
                    entry.name,
                    entry.description,
                    lifecycle_as_str(entry.lifecycle),
                    project_id,
                    workspace,
                    now,
                ],
            )?;
            let step_count = if !package.draft.steps.is_empty() {
                package.draft.steps.len()
            } else {
                compiled.nodes.len()
            } as i64;
            transaction.execute(
                r#"
                INSERT INTO workflow_authoring_drafts
                    (id, workflow_id, version, status, draft_spec, compiled_spec,
                     program_hash, step_count, created_at, updated_at)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)
                ON CONFLICT(id) DO UPDATE SET
                    version = excluded.version,
                    status = excluded.status,
                    draft_spec = excluded.draft_spec,
                    compiled_spec = excluded.compiled_spec,
                    program_hash = excluded.program_hash,
                    step_count = excluded.step_count,
                    updated_at = excluded.updated_at
                "#,
                params![
                    entry.draft_id,
                    entry.workflow_id,
                    entry.draft_version as i64,
                    if entry.lifecycle == WorkflowLifecycle::Published {
                        "published"
                    } else {
                        "valid"
                    },
                    draft_json,
                    compiled_json,
                    program_hash,
                    step_count,
                    now,
                ],
            )?;
            transaction.commit()?;
            drop(conn);
            if entry.lifecycle == WorkflowLifecycle::Published {
                let revisions_directory = package_path
                    .parent()
                    .expect("workflow package has a parent")
                    .join("revisions");
                let mut imported_revision = false;
                if revisions_directory.is_dir() {
                    for revision_file in fs::read_dir(&revisions_directory)? {
                        let revision_file = revision_file?.path();
                        if revision_file.extension().and_then(|value| value.to_str())
                            != Some("json")
                        {
                            continue;
                        }
                        let encoded = fs::read(&revision_file)?;
                        let package_revision: ProjectWorkflowRevision =
                            serde_json::from_slice(&encoded).with_context(|| {
                                format!("invalid workflow revision {}", revision_file.display())
                            })?;
                        if package_revision.schema_version != 1 {
                            bail!(
                                "workflow revision {} uses unsupported schema version {}",
                                revision_file.display(),
                                package_revision.schema_version
                            );
                        }
                        let program =
                            cap_workflow_permission(package_revision.program, caller_permission)?;
                        validate_spec(&program)?;
                        let hash = hash_json(&program)?;
                        let revision_id = WorkflowRevisionId(format!(
                            "{}:r{}:{}",
                            entry.workflow_id,
                            package_revision.receipt.revision_number,
                            &hash[..16]
                        ));
                        self.revision_store
                            .publish_revision(&revision_id, &program)?;
                        let conn = self.storage.conn();
                        conn.execute(
                            r#"
                            INSERT OR IGNORE INTO workflow_authoring_revisions
                                (revision_id, workflow_id, revision_number, draft_id,
                                 draft_version, program_hash, published_at)
                            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                            "#,
                            params![
                                revision_id.0,
                                entry.workflow_id,
                                package_revision.receipt.revision_number as i64,
                                entry.draft_id,
                                package_revision.receipt.draft_version as i64,
                                hash,
                                package_revision.receipt.published_at,
                            ],
                        )?;
                        imported_revision = true;
                    }
                }
                if !imported_revision {
                    let revision_number = entry
                        .latest_revision
                        .as_ref()
                        .map_or(1, |receipt| receipt.revision_number);
                    let revision_id = WorkflowRevisionId(format!(
                        "{}:r{}:{}",
                        entry.workflow_id,
                        revision_number,
                        &program_hash[..16]
                    ));
                    self.revision_store
                        .publish_revision(&revision_id, &compiled)?;
                    let conn = self.storage.conn();
                    conn.execute(
                        r#"
                        INSERT OR IGNORE INTO workflow_authoring_revisions
                            (revision_id, workflow_id, revision_number, draft_id, draft_version,
                             program_hash, published_at)
                        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                        "#,
                        params![
                            revision_id.0,
                            entry.workflow_id,
                            revision_number as i64,
                            entry.draft_id,
                            entry.draft_version as i64,
                            program_hash,
                            now,
                        ],
                    )?;
                }
            }
            imported += 1;
        }
        Ok(imported)
    }

    pub fn get_library_entry(&self, workflow_id: &str) -> Result<WorkflowLibraryEntry> {
        // Direct O(log N) primary-key lookup on the dedicated WAL read pool.
        let conn = self.storage.read_conn();
        let mut stmt = conn.prepare_cached(
            r#"
            SELECT f.id, f.name, f.description, f.scope_kind, f.scope_id, f.workspace,
                   f.owner_session_id, f.lifecycle, f.updated_at,
                   d.id, d.version, d.status, d.program_hash, d.draft_spec,
                   d.compiled_spec
            FROM workflow_authoring_definitions f
            JOIN workflow_authoring_drafts d ON d.workflow_id = f.id
            WHERE f.id = ?1
              AND f.lifecycle != 'transient'
              AND d.id = (
                  SELECT d2.id FROM workflow_authoring_drafts d2
                  WHERE d2.workflow_id = f.id
                  ORDER BY d2.updated_at DESC, d2.rowid DESC
                  LIMIT 1
              )
            LIMIT 1
            "#,
        )?;
        let row = stmt
            .query_row(params![workflow_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    WorkflowScope::from_columns(row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?),
                    lifecycle_from_str(&row.get::<_, String>(7)?),
                    row.get::<_, String>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, i64>(10)? as u64,
                    row.get::<_, String>(11)?,
                    row.get::<_, String>(12)?,
                    row.get::<_, String>(13)?,
                    row.get::<_, String>(14)?,
                ))
            })
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("workflow library entry not found: {workflow_id}"))?;

        let mut rev_stmt = conn.prepare_cached(
            r#"
            SELECT workflow_id, draft_id, draft_version, revision_id,
                   revision_number, program_hash, published_at
            FROM workflow_authoring_revisions
            WHERE workflow_id = ?1
            ORDER BY published_at DESC, revision_number DESC
            LIMIT 1
            "#,
        )?;
        let latest_revision = rev_stmt
            .query_row(params![workflow_id], |r| {
                Ok(PublishedWorkflowReceipt {
                    workflow_id: r.get(0)?,
                    draft_id: r.get(1)?,
                    draft_version: r.get::<_, i64>(2)? as u64,
                    revision_id: WorkflowRevisionId(r.get(3)?),
                    revision_number: r.get::<_, i64>(4)? as u64,
                    program_hash: r.get(5)?,
                    published_at: r.get(6)?,
                })
            })
            .optional()?;
        drop(rev_stmt);
        drop(stmt);
        drop(conn);

        let (
            workflow_id,
            name,
            description,
            scope,
            lifecycle,
            updated_at,
            draft_id,
            draft_version,
            draft_status,
            program_hash,
            draft_json,
            compiled_json,
        ) = row;
        let parsed_program = serde_json::from_str::<WorkflowSpec>(&compiled_json).ok();
        let mut draft: WorkflowDraftSpec =
            serde_json::from_str(&draft_json).context("invalid stored workflow draft")?;
        if draft.steps.is_empty() {
            if let Some(program) = parsed_program.as_ref() {
                if !program.nodes.is_empty() {
                    draft = synthesize_draft_from_program(
                        &name,
                        &description,
                        draft.input_schema.clone(),
                        program,
                    );
                }
            }
        }
        let step_count = if !draft.steps.is_empty() {
            draft.steps.len()
        } else {
            parsed_program.as_ref().map_or(0, |p| p.nodes.len())
        };
        Ok(WorkflowLibraryEntry {
            latest_revision,
            step_count,
            workflow: Some(draft),
            program: parsed_program,
            workflow_id,
            name,
            description,
            scope,
            lifecycle,
            source_kind: WorkflowSourceKind::Runtime,
            draft_id,
            draft_version,
            draft_status,
            program_hash,
            updated_at,
        })
    }

    pub fn resolve_published_revision(
        &self,
        workflow_id: &str,
        revision_id: Option<&str>,
    ) -> Result<PublishedWorkflowReceipt> {
        let conn = self.storage.read_conn();
        let receipt = if let Some(rev_id) = revision_id {
            let mut stmt = conn.prepare_cached(
                r#"
                SELECT workflow_id, draft_id, draft_version, revision_id,
                       revision_number, program_hash, published_at
                FROM workflow_authoring_revisions
                WHERE workflow_id = ?1 AND revision_id = ?2
                LIMIT 1
                "#,
            )?;
            stmt.query_row(params![workflow_id, rev_id], |row| {
                Ok(PublishedWorkflowReceipt {
                    workflow_id: row.get(0)?,
                    draft_id: row.get(1)?,
                    draft_version: row.get::<_, i64>(2)? as u64,
                    revision_id: WorkflowRevisionId(row.get(3)?),
                    revision_number: row.get::<_, i64>(4)? as u64,
                    program_hash: row.get(5)?,
                    published_at: row.get(6)?,
                })
            })
            .optional()?
        } else {
            let mut stmt = conn.prepare_cached(
                r#"
                SELECT workflow_id, draft_id, draft_version, revision_id,
                       revision_number, program_hash, published_at
                FROM workflow_authoring_revisions
                WHERE workflow_id = ?1
                ORDER BY published_at DESC, revision_number DESC
                LIMIT 1
                "#,
            )?;
            stmt.query_row(params![workflow_id], |row| {
                Ok(PublishedWorkflowReceipt {
                    workflow_id: row.get(0)?,
                    draft_id: row.get(1)?,
                    draft_version: row.get::<_, i64>(2)? as u64,
                    revision_id: WorkflowRevisionId(row.get(3)?),
                    revision_number: row.get::<_, i64>(4)? as u64,
                    program_hash: row.get(5)?,
                    published_at: row.get(6)?,
                })
            })
            .optional()?
        };
        receipt.ok_or_else(|| {
            anyhow::anyhow!(
                "published workflow revision not found for workflow '{}'",
                workflow_id
            )
        })
    }

    pub fn load_published_spec(&self, revision_id: &WorkflowRevisionId) -> Result<WorkflowSpec> {
        self.revision_store.load_revision(revision_id)
    }

    pub fn delete_transient_for_session(&self, session_id: &str) -> Result<usize> {
        let mut conn = self.storage.conn();
        let transaction = conn.transaction()?;
        let workflow_ids = {
            let mut statement = transaction.prepare(
                r#"
                SELECT id FROM workflow_authoring_definitions
                WHERE lifecycle = 'transient' AND owner_session_id = ?1
                "#,
            )?;
            let rows = statement.query_map(params![session_id], |row| row.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for workflow_id in &workflow_ids {
            transaction.execute(
                "DELETE FROM workflow_authoring_revisions WHERE workflow_id = ?1",
                params![workflow_id],
            )?;
            transaction.execute(
                "DELETE FROM workflow_authoring_drafts WHERE workflow_id = ?1",
                params![workflow_id],
            )?;
            transaction.execute(
                "DELETE FROM workflow_authoring_definitions WHERE id = ?1",
                params![workflow_id],
            )?;
        }
        let has_durable_runs: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'durable_workflow_runs')",
            [],
            |row| row.get(0),
        )?;
        if has_durable_runs {
            transaction.execute(
                r#"
                DELETE FROM durable_workflow_events
                WHERE run_id IN (
                    SELECT id FROM durable_workflow_runs
                    WHERE json_extract(scope, '$.session_id') = ?1
                      AND json_extract(scope, '$.trigger') IN
                          ('workflow_authoring', 'workflow_preview')
                )
                "#,
                params![session_id],
            )?;
            transaction.execute(
                r#"
                DELETE FROM durable_workflow_runs
                WHERE json_extract(scope, '$.session_id') = ?1
                  AND json_extract(scope, '$.trigger') IN
                      ('workflow_authoring', 'workflow_preview')
                "#,
                params![session_id],
            )?;
        }
        transaction.commit()?;
        Ok(workflow_ids.len())
    }

    pub fn delete_library_entry(&self, workflow_id: &str, expected_version: u64) -> Result<()> {
        let entry = self.get_library_entry(workflow_id)?;
        if entry.draft_version != expected_version {
            bail!(
                "workflow draft version conflict: expected {}, actual {}",
                expected_version,
                entry.draft_version
            );
        }
        let project_directory = match &entry.scope {
            WorkflowScope::Project { workspace, .. } => Some(project_workflow_directory(
                workspace,
                &entry.name,
                workflow_id,
            )?),
            _ => None,
        };
        let workspace_for_cleanup = match &entry.scope {
            WorkflowScope::Project { workspace, .. } => Some(workspace.clone()),
            _ => None,
        };
        let mut conn = self.storage.conn();
        let transaction = conn.transaction()?;
        transaction.execute(
            "DELETE FROM workflow_authoring_revisions WHERE workflow_id = ?1",
            params![workflow_id],
        )?;
        transaction.execute(
            "DELETE FROM workflow_authoring_drafts WHERE workflow_id = ?1",
            params![workflow_id],
        )?;
        let deleted = transaction.execute(
            "DELETE FROM workflow_authoring_definitions WHERE id = ?1",
            params![workflow_id],
        )?;
        if deleted == 0 {
            bail!("workflow library entry not found: {workflow_id}");
        }
        // Also remove any legacy canvas row with the same id so it is not re-migrated.
        let _ = transaction.execute("DELETE FROM workflows WHERE id = ?1", params![workflow_id]);
        transaction.commit()?;
        if let Some(directory) = project_directory {
            if directory.exists() {
                fs::remove_dir_all(&directory).with_context(|| {
                    format!("delete project workflow package {}", directory.display())
                })?;
            }
        }
        // Clean up any renamed project workflow folder carrying the same short id suffix.
        if let Some(workspace) = workspace_for_cleanup {
            let root = Path::new(&workspace).join(".agverse").join("workflows");
            let suffix = format!("-{}", short_workflow_id(workflow_id));
            if let Ok(entries) = fs::read_dir(&root) {
                for dir in entries.flatten() {
                    let path = dir.path();
                    if path.is_dir()
                        && path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|name| name.ends_with(&suffix))
                    {
                        let _ = fs::remove_dir_all(&path);
                    }
                }
            }
            self.invalidate_project_sync_fingerprint(&workspace);
        }
        Ok(())
    }

    /// Run `migrate_legacy_workflows` at most once per process lifetime.
    pub fn migrate_legacy_workflows_once(
        &self,
        caller_permission: &PermissionConfig,
    ) -> Result<usize> {
        if self.legacy_migrated.load(Ordering::Acquire) {
            return Ok(0);
        }
        let migrated = self.migrate_legacy_workflows(caller_permission)?;
        self.legacy_migrated.store(true, Ordering::Release);
        Ok(migrated)
    }

    /// Idempotently import any rows from the legacy `workflows` canvas tables into
    /// the unified workflow library so existing user work is preserved without split views.
    pub fn migrate_legacy_workflows(
        &self,
        caller_permission: &PermissionConfig,
    ) -> Result<usize> {
        let legacy_list = match crate::workflow::list(&self.storage) {
            Ok(list) => list,
            Err(_) => return Ok(0),
        };
        let mut migrated = 0usize;
        for header in legacy_list {
            let already_exists: bool = {
                let conn = self.storage.conn();
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM workflow_authoring_definitions WHERE id = ?1)",
                    params![header.id],
                    |row| row.get(0),
                )?
            };
            if already_exists {
                continue;
            }
            let Ok(legacy) = crate::workflow::get(&self.storage, &header.id) else {
                continue;
            };
            let draft = convert_legacy_workflow_to_draft(&legacy);
            let (compiled_json, program_hash, status) = match self.compile(&draft, caller_permission) {
                Ok(spec) => (
                    serde_json::to_string(&spec)?,
                    hash_json(&spec)?,
                    "valid".to_string(),
                ),
                Err(_) => (
                    serde_json::to_string(&empty_placeholder_spec())?,
                    String::new(),
                    "incomplete".to_string(),
                ),
            };
            let draft_id = uuid::Uuid::new_v4().to_string();
            let draft_json = serde_json::to_string(&draft)?;
            let now = if legacy.updated_at.is_empty() {
                Utc::now().to_rfc3339()
            } else {
                legacy.updated_at.clone()
            };
            let mut conn = self.storage.conn();
            let tx = conn.transaction()?;
            tx.execute(
                r#"
                INSERT OR IGNORE INTO workflow_authoring_definitions
                    (id, name, description, lifecycle, scope_kind, scope_id,
                     workspace, owner_session_id, created_at, updated_at)
                VALUES (?1, ?2, ?3, 'draft', 'user', '', '', '', ?4, ?5)
                "#,
                params![
                    legacy.id,
                    if legacy.name.trim().is_empty() {
                        "Untitled Workflow"
                    } else {
                        legacy.name.as_str()
                    },
                    legacy.description,
                    if legacy.created_at.is_empty() {
                        now.as_str()
                    } else {
                        legacy.created_at.as_str()
                    },
                    now,
                ],
            )?;
            let step_count = draft.steps.len() as i64;
            tx.execute(
                r#"
                INSERT INTO workflow_authoring_drafts
                    (id, workflow_id, version, status, draft_spec, compiled_spec,
                     program_hash, step_count, created_at, updated_at)
                VALUES (?1, ?2, 1, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
                "#,
                params![
                    draft_id,
                    legacy.id,
                    status,
                    draft_json,
                    compiled_json,
                    program_hash,
                    step_count,
                    now,
                ],
            )?;
            tx.commit()?;
            migrated += 1;
        }
        Ok(migrated)
    }

    /// Create a brand-new workflow in the unified library (supports empty or starter template drafts).
    pub fn create_studio_workflow(
        &self,
        mut draft: WorkflowDraftSpec,
        scope: WorkflowScope,
        caller_permission: &PermissionConfig,
    ) -> Result<WorkflowLibraryEntry> {
        if matches!(scope, WorkflowScope::Session { .. }) {
            bail!("studio workflow must use user or project scope");
        }
        if draft.name.trim().is_empty() {
            draft.name = "Untitled Workflow".to_string();
        }
        let workflow_id = uuid::Uuid::new_v4().to_string();
        let draft_id = uuid::Uuid::new_v4().to_string();
        let (compiled_json, program_hash, status) = match self.compile(&draft, caller_permission) {
            Ok(spec) => (
                serde_json::to_string(&spec)?,
                hash_json(&spec)?,
                "valid".to_string(),
            ),
            Err(_) => (
                serde_json::to_string(&empty_placeholder_spec())?,
                String::new(),
                "incomplete".to_string(),
            ),
        };
        let draft_json = serde_json::to_string(&draft)?;
        let (scope_kind, scope_id, workspace, owner_session_id) = scope.columns();
        let now = Utc::now().to_rfc3339();
        let mut conn = self.storage.conn();
        let tx = conn.transaction()?;
        tx.execute(
            r#"
            INSERT INTO workflow_authoring_definitions
                (id, name, description, lifecycle, scope_kind, scope_id,
                 workspace, owner_session_id, created_at, updated_at)
            VALUES (?1, ?2, ?3, 'draft', ?4, ?5, ?6, ?7, ?8, ?8)
            "#,
            params![
                workflow_id,
                draft.name,
                draft.description,
                scope_kind,
                scope_id,
                workspace,
                owner_session_id,
                now,
            ],
        )?;
        let step_count = draft.steps.len() as i64;
        tx.execute(
            r#"
            INSERT INTO workflow_authoring_drafts
                (id, workflow_id, version, status, draft_spec, compiled_spec,
                 program_hash, step_count, created_at, updated_at)
            VALUES (?1, ?2, 1, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
            "#,
            params![
                draft_id,
                workflow_id,
                status,
                draft_json,
                compiled_json,
                program_hash,
                step_count,
                now,
            ],
        )?;
        tx.commit()?;
        drop(conn);
        if matches!(scope, WorkflowScope::Project { .. }) && status == "valid" {
            let _ = self.write_project_package(&workflow_id);
        }
        self.get_library_entry(&workflow_id)
    }

    /// Save changes to an existing workflow on the SAME `workflow_id`.
    /// Allows saving work-in-progress incomplete graphs (marking status = "incomplete").
    pub fn save_studio_workflow(
        &self,
        workflow_id: &str,
        mut draft: WorkflowDraftSpec,
        new_scope: Option<WorkflowScope>,
        caller_permission: &PermissionConfig,
    ) -> Result<WorkflowLibraryEntry> {
        if draft.name.trim().is_empty() {
            draft.name = "Untitled Workflow".to_string();
        }
        let existing = self.get_library_entry(workflow_id)?;
        let target_scope = new_scope.unwrap_or_else(|| existing.scope.clone());
        if matches!(target_scope, WorkflowScope::Session { .. }) {
            bail!("studio workflow must use user or project scope");
        }
        let (compiled_json, program_hash, status) = match self.compile(&draft, caller_permission) {
            Ok(spec) => (
                serde_json::to_string(&spec)?,
                hash_json(&spec)?,
                "valid".to_string(),
            ),
            Err(_) => (
                serde_json::to_string(&empty_placeholder_spec())?,
                String::new(),
                "incomplete".to_string(),
            ),
        };
        let draft_json = serde_json::to_string(&draft)?;
        let (scope_kind, scope_id, workspace, owner_session_id) = target_scope.columns();
        let now = Utc::now().to_rfc3339();
        let mut conn = self.storage.conn();
        let tx = conn.transaction()?;

        let step_count = draft.steps.len() as i64;
        if existing.draft_status == "published" {
            let derived_draft_id = uuid::Uuid::new_v4().to_string();
            tx.execute(
                r#"
                INSERT INTO workflow_authoring_drafts
                    (id, workflow_id, version, status, draft_spec, compiled_spec,
                     program_hash, step_count, created_at, updated_at)
                VALUES (?1, ?2, 1, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
                "#,
                params![
                    derived_draft_id,
                    workflow_id,
                    status,
                    draft_json,
                    compiled_json,
                    program_hash,
                    step_count,
                    now,
                ],
            )?;
        } else {
            let next_version = existing.draft_version + 1;
            tx.execute(
                r#"
                UPDATE workflow_authoring_drafts
                SET version = ?2, status = ?3, draft_spec = ?4,
                    compiled_spec = ?5, program_hash = ?6, step_count = ?7, updated_at = ?8
                WHERE id = ?1
                "#,
                params![
                    existing.draft_id,
                    next_version as i64,
                    status,
                    draft_json,
                    compiled_json,
                    program_hash,
                    step_count,
                    now,
                ],
            )?;
        }
        tx.execute(
            r#"
            UPDATE workflow_authoring_definitions
            SET name = ?2, description = ?3, scope_kind = ?4, scope_id = ?5,
                workspace = ?6, owner_session_id = ?7, updated_at = ?8
            WHERE id = ?1
            "#,
            params![
                workflow_id,
                draft.name,
                draft.description,
                scope_kind,
                scope_id,
                workspace,
                owner_session_id,
                now,
            ],
        )?;
        tx.commit()?;
        drop(conn);
        if matches!(target_scope, WorkflowScope::Project { .. }) && status == "valid" {
            let _ = self.write_project_package(workflow_id);
        }
        self.get_library_entry(workflow_id)
    }

    pub fn rename_workflow(
        &self,
        workflow_id: &str,
        name: String,
        description: Option<String>,
        caller_permission: &PermissionConfig,
    ) -> Result<WorkflowLibraryEntry> {
        let entry = self.get_library_entry(workflow_id)?;
        let mut draft = entry.workflow.unwrap_or_default();
        draft.name = if name.trim().is_empty() {
            "Untitled Workflow".to_string()
        } else {
            name.trim().to_string()
        };
        if let Some(desc) = description {
            draft.description = desc;
        }
        self.save_studio_workflow(workflow_id, draft, None, caller_permission)
    }

    pub fn duplicate_workflow(
        &self,
        workflow_id: &str,
        new_name: Option<String>,
        scope: Option<WorkflowScope>,
        caller_permission: &PermissionConfig,
    ) -> Result<WorkflowLibraryEntry> {
        let entry = self.get_library_entry(workflow_id)?;
        let mut draft = entry.workflow.unwrap_or_default();
        draft.name = new_name
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| format!("{} (Copy)", entry.name));
        let target_scope = scope.unwrap_or(entry.scope);
        self.create_studio_workflow(draft, target_scope, caller_permission)
    }

    /// Rich per-node validation for the Studio UI before running or publishing.
    pub fn validate_draft(
        &self,
        draft: &WorkflowDraftSpec,
        caller_permission: &PermissionConfig,
    ) -> crate::workflow::ValidationResult {
        use crate::workflow::{Severity, ValidationIssue, ValidationResult};
        let mut issues = Vec::new();

        if draft.name.trim().is_empty() {
            issues.push(ValidationIssue {
                severity: Severity::Error,
                code: "empty_name".to_string(),
                message: "Workflow name must not be empty".to_string(),
                node_ids: vec![],
            });
        }
        if draft.steps.is_empty() {
            issues.push(ValidationIssue {
                severity: Severity::Error,
                code: "empty_workflow".to_string(),
                message: "Add at least one step to the workflow".to_string(),
                node_ids: vec![],
            });
        }
        if let Err(err) = jsonschema::validator_for(&draft.input_schema) {
            issues.push(ValidationIssue {
                severity: Severity::Error,
                code: "invalid_input_schema".to_string(),
                message: format!("Invalid input schema: {err}"),
                node_ids: vec![],
            });
        }

        let mut seen_keys = std::collections::HashSet::new();
        let mut seen_output_keys: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        let all_keys: std::collections::HashSet<&str> =
            draft.steps.iter().map(|s| s.key.0.as_str()).collect();

        for step in &draft.steps {
            let key = step.key.0.as_str();
            let display = if step.label.is_empty() { key } else { &step.label };
            if key.trim().is_empty() {
                issues.push(ValidationIssue {
                    severity: Severity::Error,
                    code: "empty_key".to_string(),
                    message: format!("Step '{display}' has an empty key"),
                    node_ids: vec![step.key.0.clone()],
                });
            } else if !seen_keys.insert(key.to_string()) {
                issues.push(ValidationIssue {
                    severity: Severity::Error,
                    code: "duplicate_key".to_string(),
                    message: format!("Duplicate step key '{key}'"),
                    node_ids: vec![step.key.0.clone()],
                });
            }

            if !step.output_key.trim().is_empty() {
                if let Some(prev) =
                    seen_output_keys.insert(step.output_key.clone(), step.key.0.clone())
                {
                    issues.push(ValidationIssue {
                        severity: Severity::Warning,
                        code: "duplicate_output_key".to_string(),
                        message: format!(
                            "Steps '{prev}' and '{}' both write to state key '{}'",
                            step.key.0, step.output_key
                        ),
                        node_ids: vec![prev, step.key.0.clone()],
                    });
                }
            }

            for dep in &step.after {
                if !all_keys.contains(dep.0.as_str()) {
                    issues.push(ValidationIssue {
                        severity: Severity::Error,
                        code: "missing_dependency".to_string(),
                        message: format!(
                            "Step '{display}' depends on missing step '{}'",
                            dep.0
                        ),
                        node_ids: vec![step.key.0.clone()],
                    });
                }
            }

            match step.kind {
                DraftStepKind::Agent => {
                    match &step.agent {
                        None => issues.push(ValidationIssue {
                            severity: Severity::Error,
                            code: "missing_agent".to_string(),
                            message: format!("Agent step '{display}' has no agent configured"),
                            node_ids: vec![step.key.0.clone()],
                        }),
                        Some(AgentBinding::Saved { agent_id, .. }) => {
                            if agent_id.trim().is_empty() {
                                issues.push(ValidationIssue {
                                    severity: Severity::Error,
                                    code: "missing_agent".to_string(),
                                    message: format!("Agent step '{display}' has no saved agent selected"),
                                    node_ids: vec![step.key.0.clone()],
                                });
                            } else if agent_registry::get(&self.storage, agent_id).is_err() {
                                issues.push(ValidationIssue {
                                    severity: Severity::Error,
                                    code: "unknown_agent".to_string(),
                                    message: format!(
                                        "Agent step '{display}' references agent '{agent_id}' which no longer exists"
                                    ),
                                    node_ids: vec![step.key.0.clone()],
                                });
                            }
                        }
                        Some(AgentBinding::Inline { blueprint }) => {
                            if blueprint.name.trim().is_empty() {
                                issues.push(ValidationIssue {
                                    severity: Severity::Error,
                                    code: "invalid_inline_agent".to_string(),
                                    message: format!("Inline agent step '{display}' needs a name"),
                                    node_ids: vec![step.key.0.clone()],
                                });
                            }
                        }
                    }
                    if step.instruction.trim().is_empty() {
                        issues.push(ValidationIssue {
                            severity: Severity::Error,
                            code: "empty_instruction".to_string(),
                            message: format!("Agent step '{display}' needs a prompt / instruction"),
                            node_ids: vec![step.key.0.clone()],
                        });
                    }
                    if let Some(schema) = &step.output_schema {
                        if schema.is_object() {
                            if let Err(err) = jsonschema::validator_for(schema) {
                                issues.push(ValidationIssue {
                                    severity: Severity::Error,
                                    code: "invalid_output_schema".to_string(),
                                    message: format!(
                                        "Step '{display}' has invalid JSON Schema: {err}"
                                    ),
                                    node_ids: vec![step.key.0.clone()],
                                });
                            }
                        }
                    }
                }
                DraftStepKind::Router => {
                    let router_cfg = step.config.get("router").unwrap_or(&step.config);
                    let has_rules = router_cfg
                        .get("rules")
                        .and_then(Value::as_array)
                        .is_some_and(|r| !r.is_empty());
                    let has_default = router_cfg
                        .get("default")
                        .and_then(Value::as_array)
                        .is_some_and(|d| !d.is_empty());
                    if !has_rules && !has_default {
                        issues.push(ValidationIssue {
                            severity: Severity::Warning,
                            code: "empty_router".to_string(),
                            message: format!(
                                "Router '{display}' has no routing rules or default targets"
                            ),
                            node_ids: vec![step.key.0.clone()],
                        });
                    }
                }
                DraftStepKind::Loop => {
                    let max_iters = step
                        .config
                        .get("max_iterations")
                        .and_then(Value::as_u64)
                        .unwrap_or(3);
                    if max_iters == 0 {
                        issues.push(ValidationIssue {
                            severity: Severity::Error,
                            code: "invalid_loop".to_string(),
                            message: format!("Loop '{display}' max_iterations must be >= 1"),
                            node_ids: vec![step.key.0.clone()],
                        });
                    }
                    let body_steps: Vec<DraftStep> = step
                        .config
                        .get("body_steps")
                        .cloned()
                        .and_then(|v| serde_json::from_value(v).ok())
                        .unwrap_or_default();
                    if body_steps.is_empty() {
                        issues.push(ValidationIssue {
                            severity: Severity::Error,
                            code: "empty_loop_body".to_string(),
                            message: format!(
                                "Loop '{display}' needs at least one step inside its body"
                            ),
                            node_ids: vec![step.key.0.clone()],
                        });
                    }
                }
                DraftStepKind::Approval | DraftStepKind::Output => {}
            }
        }

        if !issues.iter().any(|i| i.severity == Severity::Error) {
            if let Err(err) = self.compile(draft, caller_permission) {
                issues.push(ValidationIssue {
                    severity: Severity::Error,
                    code: "compile_error".to_string(),
                    message: err.to_string(),
                    node_ids: vec![],
                });
            }
        }

        let valid = !issues.iter().any(|i| i.severity == Severity::Error);
        ValidationResult { valid, issues }
    }

    pub fn publish_imported_program(
        &self,
        request_id: &str,
        name: String,
        description: String,
        input_schema: Value,
        program: WorkflowSpec,
        scope: WorkflowScope,
    ) -> Result<PublishedWorkflowReceipt> {
        ensure_request_id(request_id)?;
        if let Some(receipt) = self.load_idempotent_response(request_id, "publish_imported")? {
            return serde_json::from_str(&receipt)
                .context("invalid stored imported workflow publish receipt");
        }
        if matches!(scope, WorkflowScope::Session { .. }) {
            bail!("an imported workflow must use project or user scope");
        }
        validate_spec(&program)?;
        let workflow_id = uuid::Uuid::new_v4().to_string();
        let draft_id = uuid::Uuid::new_v4().to_string();
        let program_hash = hash_json(&program)?;
        let revision_id = WorkflowRevisionId(format!("{}:r1:{}", workflow_id, &program_hash[..16]));
        self.revision_store
            .publish_revision(&revision_id, &program)?;
        let now = Utc::now().to_rfc3339();
        let draft = synthesize_draft_from_program(&name, &description, input_schema, &program);
        let (scope_kind, scope_id, workspace, owner_session_id) = scope.columns();
        let receipt = PublishedWorkflowReceipt {
            workflow_id: workflow_id.clone(),
            draft_id: draft_id.clone(),
            draft_version: 1,
            revision_id,
            revision_number: 1,
            program_hash: program_hash.clone(),
            published_at: now.clone(),
        };
        let mut conn = self.storage.conn();
        let transaction = conn.transaction()?;
        transaction.execute(
            r#"
            INSERT INTO workflow_authoring_definitions
                (id, name, description, lifecycle, scope_kind, scope_id, workspace,
                 owner_session_id, created_at, updated_at)
            VALUES (?1, ?2, ?3, 'published', ?4, ?5, ?6, ?7, ?8, ?8)
            "#,
            params![
                workflow_id,
                name,
                description,
                scope_kind,
                scope_id,
                workspace,
                owner_session_id,
                now,
            ],
        )?;
        let step_count = if !draft.steps.is_empty() {
            draft.steps.len()
        } else {
            program.nodes.len()
        } as i64;
        transaction.execute(
            r#"
            INSERT INTO workflow_authoring_drafts
                (id, workflow_id, version, status, draft_spec, compiled_spec,
                 program_hash, step_count, created_at, updated_at)
            VALUES (?1, ?2, 1, 'published', ?3, ?4, ?5, ?6, ?7, ?7)
            "#,
            params![
                draft_id,
                workflow_id,
                serde_json::to_string(&draft)?,
                serde_json::to_string(&program)?,
                program_hash,
                step_count,
                now,
            ],
        )?;
        transaction.execute(
            r#"
            INSERT INTO workflow_authoring_revisions
                (revision_id, workflow_id, revision_number, draft_id, draft_version,
                 program_hash, published_at)
            VALUES (?1, ?2, 1, ?3, 1, ?4, ?5)
            "#,
            params![
                receipt.revision_id.0,
                workflow_id,
                draft_id,
                receipt.program_hash,
                now,
            ],
        )?;
        transaction.execute(
            r#"
            INSERT INTO workflow_authoring_requests
                (request_id, operation, response, created_at)
            VALUES (?1, 'publish_imported', ?2, ?3)
            "#,
            params![request_id, serde_json::to_string(&receipt)?, now],
        )?;
        transaction.commit()?;
        drop(conn);
        if matches!(scope, WorkflowScope::Project { .. }) {
            self.write_project_package(&receipt.workflow_id)?;
            self.write_project_revision(&receipt)?;
        }
        Ok(receipt)
    }

    pub fn publish(&self, request: PublishWorkflowDraft) -> Result<PublishedWorkflowReceipt> {
        ensure_request_id(&request.request_id)?;
        if let Some(receipt) = self.load_idempotent_response(&request.request_id, "publish")? {
            return serde_json::from_str(&receipt).context("invalid stored publish receipt");
        }
        let draft = self.get_draft(&request.draft_id)?;
        if draft.receipt.lifecycle == WorkflowLifecycle::Transient {
            bail!("workflow must be saved to the Library before it can be published");
        }
        if draft.receipt.version != request.expected_version {
            bail!(
                "workflow draft version conflict: expected {}, actual {}",
                request.expected_version,
                draft.receipt.version
            );
        }
        validate_spec(&draft.compiled)?;
        let conn = self.storage.conn();
        let revision_number = conn.query_row(
            r#"
            SELECT COALESCE(MAX(revision_number), 0) + 1
            FROM workflow_authoring_revisions
            WHERE workflow_id = ?1
            "#,
            params![draft.receipt.workflow_id],
            |row| row.get::<_, i64>(0),
        )? as u64;
        drop(conn);
        let revision_id = WorkflowRevisionId(format!(
            "{}:r{}:{}",
            draft.receipt.workflow_id,
            revision_number,
            &draft.receipt.program_hash[..16]
        ));
        self.revision_store
            .publish_revision(&revision_id, &draft.compiled)?;

        let published_at = Utc::now().to_rfc3339();
        let receipt = PublishedWorkflowReceipt {
            workflow_id: draft.receipt.workflow_id.clone(),
            draft_id: draft.receipt.draft_id.clone(),
            draft_version: draft.receipt.version,
            revision_id,
            revision_number,
            program_hash: draft.receipt.program_hash.clone(),
            published_at: published_at.clone(),
        };
        let mut conn = self.storage.conn();
        let transaction = conn.transaction()?;
        transaction.execute(
            r#"
            INSERT INTO workflow_authoring_revisions
                (revision_id, workflow_id, revision_number, draft_id, draft_version,
                 program_hash, published_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            "#,
            params![
                receipt.revision_id.0,
                receipt.workflow_id,
                receipt.revision_number as i64,
                receipt.draft_id,
                receipt.draft_version as i64,
                receipt.program_hash,
                receipt.published_at,
            ],
        )?;
        transaction.execute(
            "UPDATE workflow_authoring_drafts SET status = 'published' WHERE id = ?1",
            params![request.draft_id],
        )?;
        transaction.execute(
            r#"
            UPDATE workflow_authoring_definitions
            SET lifecycle = 'published', updated_at = ?2
            WHERE id = ?1
            "#,
            params![receipt.workflow_id, published_at],
        )?;
        transaction.execute(
            r#"
            INSERT INTO workflow_authoring_requests
                (request_id, operation, response, created_at)
            VALUES (?1, 'publish', ?2, ?3)
            "#,
            params![
                request.request_id,
                serde_json::to_string(&receipt)?,
                published_at
            ],
        )?;
        transaction.commit()?;
        drop(conn);
        if matches!(draft.receipt.scope, WorkflowScope::Project { .. }) {
            self.write_project_package(&receipt.workflow_id)?;
            self.write_project_revision(&receipt)?;
        }
        Ok(receipt)
    }

    fn write_project_package(&self, workflow_id: &str) -> Result<()> {
        let entry = self.get_library_entry(workflow_id)?;
        let WorkflowScope::Project { workspace, .. } = &entry.scope else {
            return Ok(());
        };
        let workspace_key = workspace.clone();
        let draft = entry
            .workflow
            .clone()
            .ok_or_else(|| anyhow::anyhow!("project workflow is missing its draft"))?;
        let compiled = match entry.program.clone() {
            Some(spec) => spec,
            None => self.get_draft(&entry.draft_id)?.compiled,
        };
        let directory = project_workflow_directory(&workspace_key, &entry.name, workflow_id)?;
        fs::create_dir_all(&directory)
            .with_context(|| format!("create workflow directory {}", directory.display()))?;
        let res = write_json_atomically(
            &directory.join("workflow.json"),
            &ProjectWorkflowPackage {
                schema_version: 1,
                definition: entry,
                draft,
                program: Some(compiled),
            },
        );
        self.invalidate_project_sync_fingerprint(&workspace_key);
        res
    }

    fn write_project_revision(&self, receipt: &PublishedWorkflowReceipt) -> Result<()> {
        let entry = self.get_library_entry(&receipt.workflow_id)?;
        let WorkflowScope::Project { workspace, .. } = &entry.scope else {
            return Ok(());
        };
        let workspace_key = workspace.clone();
        let directory = project_workflow_directory(&workspace_key, &entry.name, &entry.workflow_id)?
            .join("revisions");
        fs::create_dir_all(&directory)
            .with_context(|| format!("create revision directory {}", directory.display()))?;
        let spec = self.revision_store.load_revision(&receipt.revision_id)?;
        let filename = format!(
            "{:04}-{}.json",
            receipt.revision_number,
            &receipt.program_hash[..16]
        );
        let res = write_json_atomically(
            &directory.join(filename),
            &serde_json::json!({
                "schema_version": 1,
                "receipt": receipt,
                "program": spec,
            }),
        );
        self.invalidate_project_sync_fingerprint(&workspace_key);
        res
    }

    pub fn compile(
        &self,
        draft: &WorkflowDraftSpec,
        caller_permission: &PermissionConfig,
    ) -> Result<WorkflowSpec> {
        if draft.name.trim().is_empty() {
            bail!("workflow name must not be empty");
        }
        if draft.steps.is_empty() {
            bail!("workflow must contain at least one step");
        }
        jsonschema::validator_for(&draft.input_schema).context("invalid workflow input_schema")?;
        if draft.policy.max_concurrency == 0 {
            bail!("workflow max_concurrency must be greater than zero");
        }
        let effective_ceiling = apply_trust_mode_ceiling(&draft.trust_mode, caller_permission);
        let nodes = self.compile_steps(&draft.steps, &effective_ceiling)?;
        let result = match &draft.result {
            ValueExpr::Literal { value } if value.is_null() => {
                let last_key = nodes
                    .iter()
                    .rev()
                    .find(|n| matches!(n.kind, NodeKind::Output))
                    .or_else(|| nodes.last())
                    .map(|n| n.key.clone())
                    .ok_or_else(|| anyhow::anyhow!("workflow has no steps"))?;
                ValueExpr::NodeOutput {
                    node: last_key,
                    pointer: String::new(),
                }
            }
            other => other.clone(),
        };
        let spec = WorkflowSpec {
            schema_version: 1,
            nodes,
            result,
            policy: draft.policy.clone(),
        };
        validate_spec(&spec)?;
        Ok(spec)
    }

    fn compile_steps(
        &self,
        steps: &[DraftStep],
        effective_ceiling: &PermissionConfig,
    ) -> Result<Vec<NodeSpec>> {
        let mut nodes = Vec::with_capacity(steps.len());
        let mut agent_cache: HashMap<String, AgentDef> = HashMap::new();
        for step in steps {
            if step.key.0.trim().is_empty() {
                bail!("workflow step key must not be empty");
            }
            if step.retry.max_attempts == 0 {
                bail!(
                    "workflow step '{}' max_attempts must be greater than zero",
                    step.key.0
                );
            }
            if step.timeout_ms == Some(0) {
                bail!(
                    "workflow step '{}' timeout_ms must be greater than zero",
                    step.key.0
                );
            }

            let label = if step.label.trim().is_empty() {
                step.key.0.clone()
            } else {
                step.label.clone()
            };

            let upstream_inputs = || {
                step.after
                    .iter()
                    .enumerate()
                    .map(|(index, dependency)| {
                        let port = if step.after.len() == 1 {
                            "upstream".to_string()
                        } else {
                            format!("upstream_{index}")
                        };
                        (
                            port,
                            ValueExpr::NodeOutput {
                                node: dependency.clone(),
                                pointer: String::new(),
                            },
                        )
                    })
                    .collect::<BTreeMap<_, _>>()
            };

            let (kind, inputs, effect, resources) = match step.kind {
                DraftStepKind::Agent => {
                    if step.instruction.trim().is_empty() {
                        bail!(
                            "workflow step '{}' instruction must not be empty",
                            step.key.0
                        );
                    }
                    let binding = step.agent.as_ref().ok_or_else(|| {
                        anyhow::anyhow!("agent step '{}' is missing an agent binding", step.key.0)
                    })?;
                    let (mut agent, record_history) = match binding {
                        AgentBinding::Saved {
                            agent_id,
                            revision_id,
                        } => {
                            let agent = if let Some(cached) = agent_cache.get(agent_id) {
                                cached.clone()
                            } else {
                                let loaded = agent_registry::get(&self.storage, agent_id)
                                    .with_context(|| {
                                        format!("resolve workflow agent '{agent_id}'")
                                    })?;
                                agent_cache.insert(agent_id.clone(), loaded.clone());
                                loaded
                            };
                            if !revision_id.is_empty() && revision_id != &agent.updated_at {
                                bail!(
                                    "workflow agent '{}' changed after selection; refresh the catalog",
                                    agent_id
                                );
                            }
                            (agent, true)
                        }
                        AgentBinding::Inline { blueprint } => (inline_agent(blueprint)?, false),
                    };
                    if !step.model_override.trim().is_empty() {
                        agent.model = step.model_override.trim().to_string();
                    }
                    if let Some(max_iters) = step.max_iterations_override.filter(|&v| v > 0) {
                        agent.max_iterations = max_iters;
                    }
                    if let Some(schema) = &step.output_schema {
                        if schema.is_object() {
                            jsonschema::validator_for(schema).with_context(|| {
                                format!("invalid output_schema on step '{}'", step.key.0)
                            })?;
                        }
                    }
                    let requested =
                        agent_registry::build_permission_config(&agent, effective_ceiling);
                    let permission = intersect_permission_ceiling(effective_ceiling, requested);
                    let effect = classify_agent_effect(&agent.tools, &permission);

                    let mut inputs = step.inputs.clone();
                    let uses_template = step.instruction.contains("{{");
                    let instruction_expr = if uses_template {
                        ValueExpr::Template {
                            template: step.instruction.clone(),
                        }
                    } else {
                        ValueExpr::Literal {
                            value: Value::String(step.instruction.clone()),
                        }
                    };
                    if inputs
                        .insert("instruction".to_string(), instruction_expr)
                        .is_some()
                    {
                        bail!(
                            "workflow step '{}' may not override reserved input 'instruction'",
                            step.key.0
                        );
                    }
                    // If the user didn't reference variables via `{{...}}` and didn't
                    // specify explicit `inputs`, pass upstream outputs (or run input)
                    // automatically so dragging A -> B works out of the box!
                    if !uses_template && step.inputs.is_empty() {
                        if step.after.is_empty() {
                            inputs.insert(
                                "input".to_string(),
                                ValueExpr::RunInput {
                                    pointer: String::new(),
                                },
                            );
                        } else {
                            for (k, v) in upstream_inputs() {
                                inputs.entry(k).or_insert(v);
                            }
                        }
                    }

                    let lock_workspace = match step.exclusive_workspace {
                        Some(true) => true,
                        Some(false) => false,
                        None => effect == EffectPolicy::WorkspaceWrite,
                    };
                    let resources = if lock_workspace {
                        vec![ResourceClaim {
                            resource: "workspace".to_string(),
                            exclusive: true,
                        }]
                    } else {
                        Vec::new()
                    };
                    (
                        NodeKind::Activity {
                            kind: CUSTOM_AGENT_ACTIVITY_KIND.to_string(),
                            config: serde_json::to_value(FrozenCustomAgentConfig {
                                agent,
                                permission,
                                record_history,
                                output_schema: step.output_schema.clone(),
                            })?,
                        },
                        inputs,
                        effect,
                        resources,
                    )
                }
                DraftStepKind::Router => {
                    let mut inputs = step.inputs.clone();
                    if inputs.is_empty() {
                        inputs = upstream_inputs();
                    }
                    (
                        NodeKind::Choice {
                            config: step.config.clone(),
                        },
                        inputs,
                        EffectPolicy::Pure,
                        Vec::new(),
                    )
                }
                DraftStepKind::Approval => {
                    let signal_name = step
                        .config
                        .get("signal_name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("approval:{}", step.key.0));
                    let prompt_template = if !step.instruction.trim().is_empty() {
                        step.instruction.clone()
                    } else {
                        step.config
                            .get("prompt")
                            .and_then(Value::as_str)
                            .unwrap_or("Approve continuing this workflow?")
                            .to_string()
                    };
                    let mut inputs = step.inputs.clone();
                    if inputs.is_empty() {
                        inputs = upstream_inputs();
                    }
                    inputs.insert(
                        "prompt".to_string(),
                        ValueExpr::Template {
                            template: prompt_template,
                        },
                    );
                    (
                        NodeKind::WaitSignal { name: signal_name },
                        inputs,
                        EffectPolicy::Pure,
                        Vec::new(),
                    )
                }
                DraftStepKind::Loop => {
                    let max_iterations = step
                        .config
                        .get("max_iterations")
                        .and_then(Value::as_u64)
                        .unwrap_or(3) as u32;
                    if max_iterations == 0 {
                        bail!("loop step '{}' max_iterations must be > 0", step.key.0);
                    }
                    let exit_field = step
                        .config
                        .get("exit_field")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let exit_value = step
                        .config
                        .get("exit_value")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let body_steps: Vec<DraftStep> = step
                        .config
                        .get("body_steps")
                        .cloned()
                        .and_then(|v| serde_json::from_value(v).ok())
                        .unwrap_or_default();
                    if body_steps.is_empty() {
                        bail!(
                            "loop step '{}' must contain at least one body step",
                            step.key.0
                        );
                    }
                    let body_nodes = self.compile_steps(&body_steps, effective_ceiling)?;
                    let body_result = body_nodes
                        .last()
                        .map(|n| ValueExpr::NodeOutput {
                            node: n.key.clone(),
                            pointer: String::new(),
                        })
                        .unwrap_or(ValueExpr::Literal { value: Value::Null });
                    let body_spec = WorkflowSpec {
                        schema_version: 1,
                        nodes: body_nodes,
                        result: body_result,
                        policy: WorkflowPolicy::default(),
                    };
                    validate_spec(&body_spec)?;
                    let mut inputs = step.inputs.clone();
                    if inputs.is_empty() {
                        inputs = upstream_inputs();
                    }
                    (
                        NodeKind::Loop {
                            body: Box::new(body_spec),
                            max_iterations,
                            exit_field,
                            exit_value,
                        },
                        inputs,
                        EffectPolicy::ReadOnly,
                        Vec::new(),
                    )
                }
                DraftStepKind::Output => {
                    let mut inputs = step.inputs.clone();
                    if !step.instruction.trim().is_empty() {
                        inputs.insert(
                            "value".to_string(),
                            ValueExpr::Template {
                                template: step.instruction.clone(),
                            },
                        );
                    } else if inputs.is_empty() {
                        inputs = upstream_inputs();
                    }
                    (NodeKind::Output, inputs, EffectPolicy::Pure, Vec::new())
                }
            };

            nodes.push(NodeSpec {
                key: step.key.clone(),
                label,
                kind,
                inputs,
                after: step.after.clone(),
                output_key: step.output_key.clone(),
                when: step.when.clone(),
                retry: step.retry.clone(),
                timeout_ms: step.timeout_ms,
                effect,
                resources,
            });
        }
        Ok(nodes)
    }

    fn load_idempotent_response(
        &self,
        request_id: &str,
        operation: &str,
    ) -> Result<Option<String>> {
        let conn = self.storage.conn();
        let response = conn
            .query_row(
                r#"
                SELECT operation, response
                FROM workflow_authoring_requests
                WHERE request_id = ?1
                "#,
                params![request_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        match response {
            Some((stored_operation, response)) if stored_operation == operation => {
                Ok(Some(response))
            }
            Some((stored_operation, _)) => bail!(
                "workflow authoring request '{}' was already used for '{}'",
                request_id,
                stored_operation
            ),
            None => Ok(None),
        }
    }
}

fn ensure_request_id(request_id: &str) -> Result<()> {
    if request_id.trim().is_empty() {
        bail!("workflow authoring request_id must not be empty");
    }
    Ok(())
}

fn cap_workflow_permission(
    mut program: WorkflowSpec,
    caller_permission: &PermissionConfig,
) -> Result<WorkflowSpec> {
    for node in &mut program.nodes {
        if let NodeKind::Activity { kind, config } = &mut node.kind {
            if kind == CUSTOM_AGENT_ACTIVITY_KIND {
                let mut frozen: FrozenCustomAgentConfig = serde_json::from_value(config.clone())
                    .context("invalid frozen custom-agent config in project workflow")?;
                frozen.permission =
                    intersect_permission_ceiling(caller_permission, frozen.permission);
                *config = serde_json::to_value(frozen)?;
            }
        }
    }
    Ok(program)
}

fn hash_json(value: &impl Serialize) -> Result<String> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(value)?)))
}

fn lifecycle_as_str(lifecycle: WorkflowLifecycle) -> &'static str {
    match lifecycle {
        WorkflowLifecycle::Transient => "transient",
        WorkflowLifecycle::Draft => "draft",
        WorkflowLifecycle::Published => "published",
    }
}

fn lifecycle_from_str(value: &str) -> WorkflowLifecycle {
    match value {
        "transient" => WorkflowLifecycle::Transient,
        "published" => WorkflowLifecycle::Published,
        _ => WorkflowLifecycle::Draft,
    }
}

fn ensure_column(
    connection: &rusqlite::Connection,
    table: &str,
    column: &str,
    definition: &str,
) -> Result<()> {
    let mut statement = connection.prepare(&format!("PRAGMA table_info({table})"))?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !columns.iter().any(|existing| existing == column) {
        connection.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"),
            [],
        )?;
    }
    Ok(())
}

fn short_workflow_id(workflow_id: &str) -> &str {
    &workflow_id[..8.min(workflow_id.len())]
}

fn empty_placeholder_spec() -> WorkflowSpec {
    WorkflowSpec {
        schema_version: 1,
        nodes: Vec::new(),
        result: ValueExpr::Literal { value: Value::Null },
        policy: WorkflowPolicy::default(),
    }
}

fn apply_trust_mode_ceiling(trust_mode: &str, caller: &PermissionConfig) -> PermissionConfig {
    let mut ceiling = caller.clone();
    if trust_mode.eq_ignore_ascii_case("readonly") {
        ceiling.mode = crate::permission::PermissionMode::Paranoid;
        ceiling.auto_allow_up_to = Some(crate::permission::DangerLevel::ReadOnly);
    }
    ceiling
}

fn convert_legacy_workflow_to_draft(legacy: &crate::workflow::WorkflowDef) -> WorkflowDraftSpec {
    use crate::workflow::NodeType;
    let mut incoming: std::collections::HashMap<&str, Vec<NodeKey>> =
        std::collections::HashMap::new();
    for edge in &legacy.edges {
        incoming
            .entry(edge.target_node_id.as_str())
            .or_default()
            .push(NodeKey(edge.source_node_id.clone()));
    }
    let mut layout_nodes = serde_json::Map::new();
    let mut steps = Vec::new();
    let mut input_node_ids = std::collections::HashSet::new();
    for node in &legacy.nodes {
        if node.node_type == NodeType::Input {
            input_node_ids.insert(node.id.as_str());
        }
    }

    for node in &legacy.nodes {
        if node.node_type == NodeType::Input {
            // In the ADK-style unified model, workflow input is native (`{{input}}`),
            // so legacy Input wrapper nodes are dropped cleanly and their edges dissolve.
            continue;
        }
        let after: Vec<NodeKey> = incoming
            .get(node.id.as_str())
            .into_iter()
            .flatten()
            .filter(|dep| !input_node_ids.contains(dep.0.as_str()))
            .cloned()
            .collect();

        layout_nodes.insert(
            node.id.clone(),
            serde_json::json!({ "x": node.position_x, "y": node.position_y }),
        );

        let kind = match node.node_type {
            NodeType::Agent => DraftStepKind::Agent,
            NodeType::Transform => DraftStepKind::Router,
            NodeType::HumanApproval => DraftStepKind::Approval,
            NodeType::Output => DraftStepKind::Output,
            NodeType::Input => continue,
        };
        let instruction = node
            .config
            .get("instruction")
            .or_else(|| node.config.get("input_template"))
            .and_then(Value::as_str)
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                if kind == DraftStepKind::Agent {
                    if node.label.trim().is_empty() {
                        "Complete the assigned task using {{input}}.".to_string()
                    } else {
                        format!("{}: handle {{{{input}}}}", node.label)
                    }
                } else {
                    String::new()
                }
            });
        let output_schema = match node.config.get("output_constraint").and_then(Value::as_str) {
            Some("json") => node
                .config
                .get("response_schema")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .or_else(|| Some(Value::String("json".to_string()))),
            _ => None,
        };
        let agent = if kind == DraftStepKind::Agent && !node.agent_id.is_empty() {
            Some(AgentBinding::Saved {
                agent_id: node.agent_id.clone(),
                revision_id: String::new(),
            })
        } else {
            None
        };
        steps.push(DraftStep {
            key: NodeKey(node.id.clone()),
            label: node.label.clone(),
            kind,
            agent,
            instruction,
            output_key: node
                .config
                .get("output_key")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            model_override: node
                .config
                .get("model_override")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            max_iterations_override: node
                .config
                .get("max_iterations_override")
                .and_then(Value::as_u64)
                .map(|v| v as usize),
            output_schema,
            exclusive_workspace: Some(false),
            config: node.config.clone(),
            inputs: BTreeMap::new(),
            after,
            when: None,
            retry: RetryPolicy::default(),
            timeout_ms: node.config.get("timeout_ms").and_then(Value::as_u64),
        });
    }

    WorkflowDraftSpec {
        name: if legacy.name.trim().is_empty() {
            "Untitled Workflow".to_string()
        } else {
            legacy.name.clone()
        },
        description: legacy.description.clone(),
        input_schema: legacy.input_schema.clone(),
        steps,
        result: ValueExpr::Literal { value: Value::Null },
        policy: WorkflowPolicy {
            max_concurrency: legacy.max_concurrent.max(1),
            on_failure: match legacy.on_node_failure {
                crate::workflow::OnNodeFailure::Abort => super::model::FailurePolicy::Abort,
                crate::workflow::OnNodeFailure::Continue
                | crate::workflow::OnNodeFailure::Skip => super::model::FailurePolicy::Continue,
            },
        },
        trust_mode: legacy.trust_mode.as_str().to_string(),
        ui_layout: serde_json::json!({ "nodes": layout_nodes }),
    }
}

fn synthesize_draft_from_program(
    name: &str,
    description: &str,
    input_schema: Value,
    program: &WorkflowSpec,
) -> WorkflowDraftSpec {
    let mut steps = Vec::new();
    for node in &program.nodes {
        let instruction = match node.inputs.get("instruction") {
            Some(ValueExpr::Literal {
                value: Value::String(s),
            })
            | Some(ValueExpr::Template { template: s }) => s.clone(),
            _ => String::new(),
        };
        let mut extra_inputs = node.inputs.clone();
        extra_inputs.remove("instruction");
        let label = if node.label.is_empty() {
            node.key.0.clone()
        } else {
            node.label.clone()
        };
        let (kind, agent, output_schema, config) = match &node.kind {
            NodeKind::Activity { config, .. } => {
                let frozen = serde_json::from_value::<FrozenCustomAgentConfig>(config.clone()).ok();
                let (binding, schema) = if let Some(frozen) = frozen {
                    let binding = if frozen.agent.id.starts_with("inline:") {
                        AgentBinding::Inline {
                            blueprint: InlineAgentBlueprint {
                                name: frozen.agent.name,
                                description: frozen.agent.description,
                                system_prompt: frozen.agent.system_prompt,
                                model: frozen.agent.model,
                                skills: frozen.agent.skills,
                                tools: frozen.agent.tools,
                                permission_mode: frozen.agent.permission_mode,
                                max_iterations: frozen.agent.max_iterations.max(1),
                                max_context_tokens: frozen.agent.max_context_tokens.max(1000),
                                icon: frozen.agent.icon,
                                color: frozen.agent.color,
                            },
                        }
                    } else {
                        AgentBinding::Saved {
                            agent_id: frozen.agent.id,
                            revision_id: String::new(),
                        }
                    };
                    (Some(binding), frozen.output_schema)
                } else {
                    (None, None)
                };
                (
                    DraftStepKind::Agent,
                    binding,
                    schema,
                    Value::Object(serde_json::Map::new()),
                )
            }
            NodeKind::Choice { config } => (DraftStepKind::Router, None, None, config.clone()),
            NodeKind::WaitSignal { name: sig } => (
                DraftStepKind::Approval,
                None,
                None,
                serde_json::json!({ "signal_name": sig }),
            ),
            NodeKind::Loop {
                body,
                max_iterations,
                exit_field,
                exit_value,
            } => {
                let body_draft =
                    synthesize_draft_from_program("", "", Value::Null, body.as_ref());
                (
                    DraftStepKind::Loop,
                    None,
                    None,
                    serde_json::json!({
                        "max_iterations": max_iterations,
                        "exit_field": exit_field,
                        "exit_value": exit_value,
                        "body_steps": body_draft.steps,
                    }),
                )
            }
            NodeKind::Output | NodeKind::Timer { .. } | NodeKind::ChildWorkflow { .. } | NodeKind::ForEach { .. } => {
                (DraftStepKind::Output, None, None, Value::Object(serde_json::Map::new()))
            }
        };
        steps.push(DraftStep {
            key: node.key.clone(),
            label,
            kind,
            agent,
            instruction,
            output_key: node.output_key.clone(),
            model_override: String::new(),
            max_iterations_override: None,
            output_schema,
            exclusive_workspace: Some(!node.resources.is_empty()),
            config,
            inputs: extra_inputs,
            after: node.after.clone(),
            when: node.when.clone(),
            retry: node.retry.clone(),
            timeout_ms: node.timeout_ms,
        });
    }
    WorkflowDraftSpec {
        name: name.to_string(),
        description: description.to_string(),
        input_schema,
        steps,
        result: program.result.clone(),
        policy: program.policy.clone(),
        trust_mode: default_trust_mode(),
        ui_layout: default_ui_layout(),
    }
}

fn project_workflow_directory(workspace: &str, name: &str, workflow_id: &str) -> Result<PathBuf> {
    let workspace = Path::new(workspace);
    if workspace.as_os_str().is_empty() || !workspace.is_absolute() {
        bail!("project workflow workspace must be an absolute path");
    }
    let mut slug = name
        .chars()
        .flat_map(char::to_lowercase)
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .collect::<String>();
    while slug.contains("--") {
        slug = slug.replace("--", "-");
    }
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "workflow" } else { slug };
    Ok(workspace.join(".agverse").join("workflows").join(format!(
        "{slug}-{}",
        &workflow_id[..8.min(workflow_id.len())]
    )))
}

fn write_json_atomically(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("workflow path has no parent: {}", path.display()))?;
    fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        uuid::Uuid::new_v4()
    ));
    let encoded = serde_json::to_vec_pretty(value)?;
    fs::write(&temporary, encoded)
        .with_context(|| format!("write temporary workflow file {}", temporary.display()))?;
    fs::rename(&temporary, path)
        .with_context(|| format!("publish workflow file {}", path.display()))?;
    Ok(())
}

fn inline_agent(blueprint: &InlineAgentBlueprint) -> Result<AgentDef> {
    if blueprint.name.trim().is_empty() {
        bail!("inline agent name must not be empty");
    }
    let system_prompt = if blueprint.system_prompt.trim().is_empty() {
        format!("You are {}, a focused AI specialist.", blueprint.name)
    } else {
        blueprint.system_prompt.clone()
    };
    if blueprint.max_iterations == 0 {
        bail!("inline agent max_iterations must be greater than zero");
    }
    if blueprint.max_context_tokens == 0 {
        bail!("inline agent max_context_tokens must be greater than zero");
    }
    if agent_registry::definition::parse_permission_mode(&blueprint.permission_mode).is_none() {
        bail!(
            "inline agent permission_mode '{}' is invalid",
            blueprint.permission_mode
        );
    }
    let hash = hash_json(blueprint)?;
    let identity = format!("inline:{}", &hash[..24]);
    Ok(AgentDef {
        id: identity.clone(),
        name: blueprint.name.clone(),
        description: blueprint.description.clone(),
        system_prompt,
        model: blueprint.model.clone(),
        skills: blueprint.skills.clone(),
        tools: blueprint.tools.clone(),
        permission_mode: blueprint.permission_mode.clone(),
        permission_rules: Value::Array(Vec::new()),
        max_iterations: blueprint.max_iterations,
        max_context_tokens: blueprint.max_context_tokens,
        memory_enabled: 0,
        memory_group: String::new(),
        icon: blueprint.icon.clone(),
        color: blueprint.color.clone(),
        created_at: identity.clone(),
        updated_at: identity,
    })
}

fn fingerprint_project_workflows_dir(root: &Path) -> Result<ProjectDirFingerprint> {
    let mut entries: ProjectDirFingerprint = Vec::new();
    for child in fs::read_dir(root)
        .with_context(|| format!("read project workflow library {}", root.display()))?
    {
        let dir = child?.path();
        let pkg = dir.join("workflow.json");
        if let Ok(meta) = fs::metadata(&pkg) {
            if meta.is_file() {
                entries.push((pkg, meta.len(), meta.modified().ok()));
            }
        }
        let rev_dir = dir.join("revisions");
        if let Ok(revs) = fs::read_dir(&rev_dir) {
            for rev in revs.flatten() {
                let p = rev.path();
                if p.extension().and_then(|v| v.to_str()) == Some("json") {
                    if let Ok(meta) = fs::metadata(&p) {
                        if meta.is_file() {
                            entries.push((p, meta.len(), meta.modified().ok()));
                        }
                    }
                }
            }
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        permission::PermissionMode,
        workflow::runtime::{InMemoryWorkflowStore, NodeKind},
    };
    use serde_json::json;

    fn service() -> (
        tempfile::TempDir,
        WorkflowAuthoringService,
        Arc<InMemoryWorkflowStore>,
    ) {
        let directory = tempfile::tempdir().expect("tempdir");
        let storage =
            Storage::new(directory.path().join("db.sqlite").to_str().expect("path")).expect("db");
        let store = Arc::new(InMemoryWorkflowStore::default());
        let service =
            WorkflowAuthoringService::new(storage, store.clone()).expect("authoring service");
        (directory, service, store)
    }

    fn inline_draft() -> WorkflowDraftSpec {
        WorkflowDraftSpec {
            name: "Summarize".to_string(),
            description: String::new(),
            input_schema: json!({"type": "object"}),
            steps: vec![DraftStep {
                key: NodeKey::from("summarize"),
                agent: Some(AgentBinding::Inline {
                    blueprint: InlineAgentBlueprint {
                        name: "Summarizer".to_string(),
                        description: String::new(),
                        system_prompt: "Summarize the supplied material.".to_string(),
                        model: String::new(),
                        skills: Vec::new(),
                        tools: vec!["read_file".to_string()],
                        permission_mode: "standard".to_string(),
                        max_iterations: 10,
                        max_context_tokens: 8_000,
                        icon: String::new(),
                        color: String::new(),
                    },
                }),
                instruction: "Create the summary.".to_string(),
                inputs: BTreeMap::from([(
                    "material".to_string(),
                    ValueExpr::RunInput {
                        pointer: "/material".to_string(),
                    },
                )]),
                ..Default::default()
            }],
            result: ValueExpr::NodeOutput {
                node: NodeKey::from("summarize"),
                pointer: String::new(),
            },
            policy: WorkflowPolicy::default(),
            ..Default::default()
        }
    }

    #[test]
    fn inline_agents_are_frozen_and_stateless() {
        let (_directory, service, _store) = service();
        let mut permission = PermissionConfig::default();
        permission.mode = PermissionMode::Developer;
        let compiled = service
            .compile(&inline_draft(), &permission)
            .expect("compile");
        let NodeKind::Activity { config, .. } = &compiled.nodes[0].kind else {
            panic!("expected activity");
        };
        assert_eq!(config["agent"]["memory_enabled"], 0);
        assert!(
            config["agent"]["id"]
                .as_str()
                .expect("id")
                .starts_with("inline:")
        );
        assert_eq!(config["record_history"], false);
        assert_eq!(compiled.nodes[0].effect, EffectPolicy::ReadOnly);
    }

    #[test]
    fn draft_updates_are_optimistic_and_idempotent() {
        let (_directory, service, _store) = service();
        let permission = PermissionConfig::default();
        let first = service
            .apply_draft(
                ApplyWorkflowDraft {
                    request_id: "create-1".to_string(),
                    draft_id: None,
                    expected_version: None,
                    workflow: inline_draft(),
                },
                &permission,
            )
            .expect("create");
        let replay = service
            .apply_draft(
                ApplyWorkflowDraft {
                    request_id: "create-1".to_string(),
                    draft_id: None,
                    expected_version: None,
                    workflow: inline_draft(),
                },
                &permission,
            )
            .expect("replay");
        assert_eq!(first.draft_id, replay.draft_id);
        assert_eq!(first.version, 1);

        let mut changed = inline_draft();
        changed.description = "Updated".to_string();
        let second = service
            .apply_draft(
                ApplyWorkflowDraft {
                    request_id: "update-1".to_string(),
                    draft_id: Some(first.draft_id.clone()),
                    expected_version: Some(1),
                    workflow: changed,
                },
                &permission,
            )
            .expect("update");
        assert_eq!(second.version, 2);
        assert!(
            service
                .apply_draft(
                    ApplyWorkflowDraft {
                        request_id: "stale".to_string(),
                        draft_id: Some(first.draft_id),
                        expected_version: Some(1),
                        workflow: inline_draft(),
                    },
                    &permission,
                )
                .unwrap_err()
                .to_string()
                .contains("version conflict")
        );
    }

    #[test]
    fn publishing_creates_immutable_runtime_revision() {
        let (_directory, service, store) = service();
        let permission = PermissionConfig::default();
        let draft = service
            .apply_draft(
                ApplyWorkflowDraft {
                    request_id: "create".to_string(),
                    draft_id: None,
                    expected_version: None,
                    workflow: inline_draft(),
                },
                &permission,
            )
            .expect("draft");
        let published = service
            .publish(PublishWorkflowDraft {
                request_id: "publish".to_string(),
                draft_id: draft.draft_id,
                expected_version: draft.version,
            })
            .expect("publish");
        let revision = store
            .load_revision(&published.revision_id)
            .expect("runtime revision");
        assert_eq!(revision.nodes.len(), 1);
        let mut edited = inline_draft();
        edited.description = "A new unpublished edit".into();
        let derived = service
            .apply_draft(
                ApplyWorkflowDraft {
                    request_id: "edit-published".into(),
                    draft_id: Some(published.draft_id.clone()),
                    expected_version: Some(published.draft_version),
                    workflow: edited,
                },
                &permission,
            )
            .expect("derived draft");
        assert_ne!(derived.draft_id, published.draft_id);
        assert_eq!(derived.version, 1);
        assert_eq!(
            hash_json(
                &store
                    .load_revision(&published.revision_id)
                    .expect("old revision")
            )
            .expect("old hash"),
            hash_json(&revision).expect("revision hash")
        );
        assert_eq!(service.list_revisions().expect("catalog").len(), 1);
    }

    #[test]
    fn invalid_graph_is_not_persisted() {
        let (_directory, service, _store) = service();
        let mut invalid = inline_draft();
        invalid.steps[0].after = vec![NodeKey::from("missing")];
        assert!(
            service
                .apply_draft(
                    ApplyWorkflowDraft {
                        request_id: "invalid".to_string(),
                        draft_id: None,
                        expected_version: None,
                        workflow: invalid,
                    },
                    &PermissionConfig::default(),
                )
                .is_err()
        );
        assert!(service.list_drafts().expect("list").is_empty());
    }

    #[test]
    fn transient_is_hidden_until_saved_and_is_cleaned_with_its_session() {
        let (_directory, service, _store) = service();
        let transient = service
            .apply_draft_in_scope(
                ApplyWorkflowDraft {
                    request_id: "temporary".into(),
                    draft_id: None,
                    expected_version: None,
                    workflow: inline_draft(),
                },
                &PermissionConfig::default(),
                WorkflowScope::Session {
                    session_id: "session-a".into(),
                },
            )
            .expect("temporary draft");
        assert_eq!(transient.lifecycle, WorkflowLifecycle::Transient);
        assert!(service.catalog(None, false).expect("catalog").is_empty());
        assert!(
            service
                .publish(PublishWorkflowDraft {
                    request_id: "publish-transient".into(),
                    draft_id: transient.draft_id,
                    expected_version: transient.version,
                })
                .unwrap_err()
                .to_string()
                .contains("must be saved")
        );
        assert_eq!(
            service
                .delete_transient_for_session("session-a")
                .expect("cleanup"),
            1
        );
        assert!(service.list_drafts().expect("drafts").is_empty());
    }

    #[test]
    fn project_draft_is_atomic_and_published_revisions_are_immutable() {
        let (directory, service, _store) = service();
        let transient = service
            .apply_draft_in_scope(
                ApplyWorkflowDraft {
                    request_id: "project-temporary".into(),
                    draft_id: None,
                    expected_version: None,
                    workflow: inline_draft(),
                },
                &PermissionConfig::default(),
                WorkflowScope::Session {
                    session_id: "session-a".into(),
                },
            )
            .expect("temporary draft");
        let saved = service
            .save_draft(SaveWorkflowDraft {
                request_id: "save-project".into(),
                draft_id: transient.draft_id,
                expected_version: transient.version,
                scope: WorkflowScope::Project {
                    project_id: "project-a".into(),
                    workspace: directory.path().to_string_lossy().into_owned(),
                },
            })
            .expect("save");
        assert_eq!(saved.lifecycle, WorkflowLifecycle::Draft);
        let package = project_workflow_directory(
            directory.path().to_str().expect("workspace"),
            "Summarize",
            &saved.workflow_id,
        )
        .expect("package")
        .join("workflow.json");
        assert!(package.is_file());
        assert!(
            package
                .parent()
                .expect("parent")
                .read_dir()
                .expect("read package")
                .all(|entry| !entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp"))
        );
        let published = service
            .publish(PublishWorkflowDraft {
                request_id: "publish-project".into(),
                draft_id: saved.draft_id,
                expected_version: saved.version,
            })
            .expect("publish");
        assert_eq!(
            service.catalog(Some("project-a"), false).expect("catalog")[0].lifecycle,
            WorkflowLifecycle::Published
        );
        assert_eq!(
            service
                .revisions_for_workflow(&published.workflow_id)
                .expect("history")
                .len(),
            1
        );
        assert!(
            package
                .parent()
                .expect("parent")
                .join("revisions")
                .read_dir()
                .expect("revisions")
                .next()
                .is_some()
        );
    }

    #[test]
    fn imported_legacy_program_exposes_a_viewable_dag() {
        let (_directory, service, _store) = service();
        let program = service
            .compile(&inline_draft(), &PermissionConfig::default())
            .expect("compile legacy-shaped program");
        let expected_nodes = program.nodes.len();
        let published = service
            .publish_imported_program(
                "legacy-import",
                "Imported legacy".into(),
                String::new(),
                json!({"type": "object"}),
                program,
                WorkflowScope::User,
            )
            .expect("publish imported program");
        let entry = service
            .get_library_entry(&published.workflow_id)
            .expect("library entry");
        let stored_program = entry.program.expect("viewable program");
        assert_eq!(stored_program.nodes.len(), expected_nodes);
        let repeated = service
            .publish_imported_program(
                "legacy-import",
                "Imported legacy".into(),
                String::new(),
                json!({"type": "object"}),
                stored_program,
                WorkflowScope::User,
            )
            .expect("repeat publish is idempotent");
        assert_eq!(repeated.workflow_id, published.workflow_id);
        assert_eq!(service.catalog(None, false).expect("catalog").len(), 1);
    }

    #[test]
    fn studio_save_and_republish_stay_on_same_workflow_id_without_duplicates() {
        let (_directory, service, _store) = service();
        let perm = PermissionConfig::default();

        // 1. Create a Studio workflow (even incomplete/empty is allowed on create!)
        let created = service
            .create_studio_workflow(
                WorkflowDraftSpec {
                    name: "My ADK Flow".to_string(),
                    ..Default::default()
                },
                WorkflowScope::User,
                &perm,
            )
            .expect("create blank studio workflow");
        assert_eq!(created.draft_status, "incomplete");

        // 2. Save a valid draft on the SAME workflow_id and publish r1
        let saved = service
            .save_studio_workflow(&created.workflow_id, inline_draft(), None, &perm)
            .expect("save valid draft");
        assert_eq!(saved.workflow_id, created.workflow_id);
        assert_eq!(saved.draft_status, "valid");
        let r1 = service
            .publish(PublishWorkflowDraft {
                request_id: "pub-r1".to_string(),
                draft_id: saved.draft_id.clone(),
                expected_version: saved.draft_version,
            })
            .expect("publish r1");
        assert_eq!(r1.revision_number, 1);

        // 3. Edit & save again -> derives a new draft on the SAME workflow_id, then publish r2
        let mut edited = inline_draft();
        edited.name = "My ADK Flow v2".to_string();
        let saved2 = service
            .save_studio_workflow(&created.workflow_id, edited, None, &perm)
            .expect("save v2 draft");
        assert_eq!(saved2.workflow_id, created.workflow_id);
        let r2 = service
            .publish(PublishWorkflowDraft {
                request_id: "pub-r2".to_string(),
                draft_id: saved2.draft_id.clone(),
                expected_version: saved2.draft_version,
            })
            .expect("publish r2");
        assert_eq!(r2.workflow_id, created.workflow_id);
        assert_eq!(r2.revision_number, 2);

        // Only ONE entry in the library (zero duplicate cloning!)
        let catalog = service.catalog(None, true).expect("catalog");
        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog[0].workflow_id, created.workflow_id);
        assert_eq!(catalog[0].latest_revision.as_ref().unwrap().revision_number, 2);

        // 4. Delete cleans it up completely
        service
            .delete_library_entry(&catalog[0].workflow_id, catalog[0].draft_version)
            .expect("delete");
        assert!(service.catalog(None, false).expect("catalog").is_empty());
    }

    #[test]
    fn migrates_legacy_canvas_workflows_idempotently() {
        let (_directory, service, _store) = service();
        let perm = PermissionConfig::default();

        // Seed a legacy canvas workflow directly in the old `workflows` table
        let legacy = crate::workflow::create(
            &service.storage,
            &crate::workflow::WorkflowDef {
                name: "Legacy Research Flow".to_string(),
                nodes: vec![
                    crate::workflow::NodeDef {
                        id: "in-1".to_string(),
                        workflow_id: String::new(),
                        node_type: crate::workflow::NodeType::Input,
                        label: "Input".to_string(),
                        agent_id: String::new(),
                        config: json!({}),
                        position_x: 0.0,
                        position_y: 0.0,
                        created_at: String::new(),
                    },
                    crate::workflow::NodeDef {
                        id: "gate-1".to_string(),
                        workflow_id: String::new(),
                        node_type: crate::workflow::NodeType::HumanApproval,
                        label: "Approve".to_string(),
                        agent_id: String::new(),
                        config: json!({ "prompt": "Proceed?" }),
                        position_x: 100.0,
                        position_y: 120.0,
                        created_at: String::new(),
                    },
                ],
                edges: vec![crate::workflow::EdgeDef {
                    id: "e1".to_string(),
                    workflow_id: String::new(),
                    source_node_id: "in-1".to_string(),
                    target_node_id: "gate-1".to_string(),
                    source_handle: String::new(),
                    target_handle: String::new(),
                    label: String::new(),
                    condition: String::new(),
                    data_mapping: json!({}),
                    created_at: String::new(),
                }],
                ..Default::default()
            },
        )
        .expect("create legacy workflow");

        let count1 = service.migrate_legacy_workflows(&perm).expect("migrate 1");
        assert_eq!(count1, 1);
        let count2 = service.migrate_legacy_workflows(&perm).expect("migrate 2");
        assert_eq!(count2, 0);

        let entry = service.get_library_entry(&legacy.id).expect("migrated entry");
        assert_eq!(entry.name, "Legacy Research Flow");
        let steps = &entry.workflow.expect("draft").steps;
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].kind, DraftStepKind::Approval);
        assert_eq!(steps[0].key.0, "gate-1");
    }

    #[test]
    fn benchmark_catalog_pk_lookup_and_batched_runtime_history() {
        use std::time::Instant;

        let (_directory, service, _store) = service();
        let perm = PermissionConfig::default();
        let long_prompt = "You are a senior domain analyst. ".repeat(120); // ~4KB prompt per step

        let mut created_ids = Vec::with_capacity(60);
        for wf_idx in 0..60 {
            let mut steps = Vec::with_capacity(6);
            for s in 0..6 {
                steps.push(DraftStep {
                    key: NodeKey(format!("step_{s}")),
                    label: format!("Analyst {s}"),
                    kind: DraftStepKind::Agent,
                    agent: Some(AgentBinding::Inline {
                        blueprint: InlineAgentBlueprint {
                            name: format!("Agent {s}"),
                            description: "Benchmark specialist".to_string(),
                            system_prompt: long_prompt.clone(),
                            model: "gpt-4o-mini".to_string(),
                            skills: vec![],
                            tools: vec!["read_file".to_string()],
                            permission_mode: "default".to_string(),
                            max_iterations: 6,
                            max_context_tokens: 32_000,
                            icon: String::new(),
                            color: String::new(),
                        },
                    }),
                    instruction: format!("Analyze stage {s} for workflow {wf_idx}"),
                    output_key: format!("stage_{s}_out"),
                    after: if s == 0 {
                        vec![]
                    } else {
                        vec![NodeKey(format!("step_{}", s - 1))]
                    },
                    ..Default::default()
                });
            }
            let entry = service
                .create_studio_workflow(
                    WorkflowDraftSpec {
                        name: format!("Benchmark Flow #{wf_idx}"),
                        description: "Realistic 6-step multi-agent workflow".to_string(),
                        steps,
                        ..Default::default()
                    },
                    WorkflowScope::User,
                    &perm,
                )
                .expect("create benchmark workflow");
            created_ids.push((entry.workflow_id, entry.program_hash));
        }

        let target_id = &created_ids[30].0;
        let target_hash = &created_ids[30].1;

        // Seed 20 durable runs (15 events each) with a NodeFailed event on step_3
        let durable_store =
            crate::workflow::runtime::SqliteWorkflowStore::new(service.storage.clone())
                .expect("durable store");
        let target_entry = service.get_library_entry(target_id).expect("target entry");
        let target_spec = target_entry.program.clone().expect("compiled spec");
        for r in 0..20 {
            let run_id = crate::workflow::runtime::RunId(format!("bench-run-{r}"));
            durable_store
                .create_or_get(crate::workflow::runtime::store::CreateStoredRun {
                    run: crate::workflow::runtime::StoredRun {
                        run_id: run_id.clone(),
                        request_id: format!("bench-req-{r}"),
                        manifest: crate::workflow::runtime::RunManifest {
                            program_hash: target_hash.clone(),
                            program: target_spec.clone(),
                            adapter_versions: BTreeMap::new(),
                        },
                        input: json!({ "task": "bench" }),
                        scope: RunScope {
                            trigger: "workflow_studio".to_string(),
                            continuation_key: target_id.clone(),
                            ..Default::default()
                        },
                    },
                })
                .expect("create durable run");
            let mut events = vec![WorkflowEventKind::RunStarted];
            for s in 0..3 {
                events.push(WorkflowEventKind::NodeCompleted {
                    node: NodeKey(format!("step_{s}")),
                    output: json!({ "summary": long_prompt.clone() }),
                    artifacts: vec![],
                });
            }
            events.push(WorkflowEventKind::NodeFailed {
                node: NodeKey::from("step_3"),
                error: "simulated timeout".to_string(),
                retryable: false,
            });
            events.push(WorkflowEventKind::RunFailed {
                error: "simulated timeout".to_string(),
            });
            durable_store
                .append(&run_id, 0, events)
                .expect("append run events");
        }

        // Interleave timing iterations so parallel `cargo test` CPU contention affects
        // both paths equally (warm up prepared statements first).
        let _ = service.catalog(None, false).expect("warmup fast");
        let _ = service.catalog(None, true).expect("warmup full");
        let _ = service.get_library_entry(target_id).expect("warmup pk");
        let _ = service.runtime_history(target_id, 20).expect("warmup hist");

        let mut fast_cat_elapsed = std::time::Duration::ZERO;
        let mut full_cat_elapsed = std::time::Duration::ZERO;
        let mut pk_elapsed = std::time::Duration::ZERO;
        let mut hist_elapsed = std::time::Duration::ZERO;

        for _ in 0..20 {
            let t = Instant::now();
            let list = service.catalog(None, false).expect("fast catalog");
            fast_cat_elapsed += t.elapsed();
            assert_eq!(list.len(), 60);
            assert!(list.iter().all(|e| e.step_count == 6 && e.workflow.is_none()));

            let t = Instant::now();
            let list = service.catalog(None, true).expect("full catalog");
            full_cat_elapsed += t.elapsed();
            assert_eq!(list.len(), 60);

            let t = Instant::now();
            let entry = service.get_library_entry(target_id).expect("pk lookup");
            pk_elapsed += t.elapsed();
            assert_eq!(entry.workflow_id, *target_id);
            assert_eq!(entry.step_count, 6);

            let t = Instant::now();
            let runs = service.runtime_history(target_id, 20).expect("runtime history");
            hist_elapsed += t.elapsed();
            assert_eq!(runs.len(), 20);
            assert!(runs.iter().all(|r| r.failed_nodes == vec!["step_3".to_string()]));
        }

        let catalog_speedup =
            full_cat_elapsed.as_secs_f64() / fast_cat_elapsed.as_secs_f64().max(1e-9);
        let pk_speedup = full_cat_elapsed.as_secs_f64() / pk_elapsed.as_secs_f64().max(1e-9);
        eprintln!(
            "[PERF-AUTHORING] 60 workflows (~3.2MB JSON) | catalog(false)={:.2}ms vs catalog(true)={:.2}ms ({:.1}x faster) | get_library_entry(PK)={:.2}ms vs old full scan ({:.1}x faster) | runtime_history(20x20 runs)={:.2}ms ({:.2}ms/call)",
            fast_cat_elapsed.as_secs_f64() * 1000.0,
            full_cat_elapsed.as_secs_f64() * 1000.0,
            catalog_speedup,
            pk_elapsed.as_secs_f64() * 1000.0,
            pk_speedup,
            hist_elapsed.as_secs_f64() * 1000.0,
            hist_elapsed.as_secs_f64() * 1000.0 / 20.0,
        );
        assert!(
            catalog_speedup > 4.0,
            "expected metadata-only catalog to be >4x faster than full JSON deserialization, got {catalog_speedup:.1}x"
        );
        assert!(
            pk_speedup > 10.0,
            "expected PK get_library_entry to be >10x faster than full-table catalog scan, got {pk_speedup:.1}x"
        );
    }
}
