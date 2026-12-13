//! Run — a single, independent execution space for one user request.
//!
//! Each Run owns:
//! - Its own [`ContextEngine`] (isolated from other Runs)
//! - Its own [`ProcessSupervisor`] (child processes killed on cancel/drop)
//! - Its own [`JoinSet`] (background tasks aborted on cancel/drop)
//! - Its own [`CancellationToken`] (propagates to model stream + tool exec)
//! - Its own permission policy copy and hook registry
//!
//! A Run is created by [`crate::runtime::RunManager`], driven by commands
//! from the frontend, and emits events via a broadcast channel.
//!
//! ## Cleanup guarantee
//!
//! Three layers ensure no leaks:
//! 1. Normal completion → explicit transition to terminal state
//! 2. Cancel → `cancel_and_cleanup` kills processes + aborts tasks
//! 3. Drop (RAII) → supervisor + join_set + cancel all fire automatically
//!
//! ## Module structure
//!
//! This module is split into focused submodules, each responsible for a
//! distinct concern within the Run's lifecycle:
//!
//! - [`lifecycle`] — main entry point, turn loop, command polling, pause/resume
//! - [`turn`] — individual turn execution, model calls, stream collection
//! - [`compact`] — context compaction (chunked drop + LLM summarization)
//! - [`recovery`] — error recovery strategies (retry, compact, model switch)
//! - [`context`] — message building, context segment refresh, goal decomposition
//! - [`helpers`] — session memory, cleanup, teardown

mod compact;
mod context;
mod helpers;
mod lifecycle;
mod recovery;
mod turn;

pub use compact::{ManualCompactOutcome, compact_context_now};

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use parking_lot::{Mutex, RwLock};

use crate::client::OpenAIClient;
use crate::config::ModelConfig;
use crate::context::ContextEngine as Context;
use crate::context::ContextUsageSnapshot;
use crate::context_processor::ContextProcessor;
use crate::runtime::guard::LoopGuard;
use crate::error_recovery::{RecoveryContext, RecoveryEngine};
use crate::hooks::HookRegistry;
use crate::mode::AgentMode;
use crate::permission::PermissionPolicy;
use crate::runtime::approval::ApprovalResolver;
use crate::runtime::brain::{Brain, ExtraToolContext};
use crate::runtime::command::RunCommand;
use crate::runtime::event::{CacheMetrics, Envelope, RunEvent, RunEventEmit, RunId};
use crate::runtime::execution::ExecutionState;
use crate::runtime::input::InputResolver;
use crate::runtime::state::RunState;
use crate::runtime::steering::SteeringController;
use crate::runtime::supervisor::ProcessSupervisor;
use crate::skills::SkillManager;
use crate::tools::ToolRegistry;
use crate::types::{Message, Role, ToolExecutionMode};

/// Threshold for detecting cache expiry due to idle time.
/// DeepSeek's prefix cache has an undocumented ~5–10 minute idle timeout.
/// We warn at 4 minutes to give headroom before the actual expiry.
const CACHE_IDLE_WARN_SECS: u64 = 240;

/// Result of running a single turn.
enum TurnOutcome {
    Final(String),
    Continue,
}

/// Outcome of a recovery attempt within model_turn.
enum RecoveryOutcome {
    Retry,
    GiveUp,
}

enum ModelTurnFailure {
    Cancelled,
    Interrupted(crate::runtime::agent_loop::StreamPartial),
    Failed(String),
}

/// Shared zero-copy snapshot of a Run's canonical full transcript and its
/// precomputed O(1) prefix SHA-256 digest.
#[derive(Clone, Default)]
pub(crate) struct TranscriptSnapshot {
    pub(crate) messages: Vec<Arc<Message>>,
    pub(crate) prefix_sha256: String,
}

/// Error type for the run loop.
pub enum RunError {
    Cancelled,
    Failed(String),
}

/// A Run is the independent execution space for a single user request.
///
/// It is constructed by [`crate::runtime::RunManager`] and runs on its own
/// tokio task. Communication with the outside world is via commands (in)
/// and events (out).
pub struct Run {
    pub id: RunId,
    pub session_id: Option<String>,
    /// Lifecycle prompt id for this Run (from `create_prompt`), if any.
    pub prompt_id: Option<String>,

    /// The shared, reusable brain.
    brain: Arc<Brain>,
    /// Workspace-scoped skill state for this Run.
    skill_manager: Option<Arc<Mutex<SkillManager>>>,

    // ── Per-Run state (not shared) ────────────────────────────────
    state: RunState,
    context: Context,
    client: OpenAIClient,
    registry: ToolRegistry,
    /// A run-scoped tool that must complete before a text-only Final is valid.
    /// Structured custom-agent mentions use this to make dispatch a runtime
    /// invariant instead of a model suggestion.
    required_tool: Option<String>,
    permission_policy: PermissionPolicy,
    hook_registry: Arc<parking_lot::Mutex<HookRegistry>>,
    recovery: RecoveryEngine,
    recovery_ctx: RecoveryContext,
    context_processors: Vec<ContextProcessor>,
    tool_execution_mode: ToolExecutionMode,

    // ── Communication channels ────────────────────────────────────
    cmd_rx: mpsc::Receiver<RunCommand>,
    event_tx: mpsc::UnboundedSender<Envelope>,
    /// Monotonic per-Run sequence counter (shared with RunManager).
    seq: Arc<AtomicU64>,
    /// The active turn's id (R7). Set when a turn starts, cleared on Run end.
    /// Events emitted during a turn carry this so the frontend can route by id
    /// instead of guessing the "active turn".
    current_turn_id: Option<String>,

    // ── Cancellation & process management ─────────────────────────
    cancel: CancellationToken,
    supervisor: Arc<Mutex<ProcessSupervisor>>,
    join_set: JoinSet<()>,

    // ── Queues for mid-run injection ──────────────────────────────
    steering: SteeringController,
    /// Queued follow-up messages — injected as user messages after the Run completes.
    follow_up_queue: VecDeque<Message>,

    // ── Pending approvals / clarification (per-Run, not global) ───
    approval_resolver: ApprovalResolver,
    input_resolver: InputResolver,

    // ── Configuration ─────────────────────────────────────────────
    max_iterations: usize,
    /// Optional hard cap on cumulative tokens spent in this Run (`None` = unlimited).
    max_run_tokens: Option<u64>,
    /// Cumulative tokens consumed across completed model turns in this Run.
    run_tokens_used: u64,
    /// Working directory for this Run. When set, tools that don't specify
    /// an explicit working_dir will execute here instead of the process CWD.
    /// Used for worktree isolation — each concurrent Run can work in its own
    /// git worktree without file conflicts.
    working_dir: Option<String>,

    /// The agent mode for this Run (Ask / Plan / Build).
    /// Immutable after construction — mode changes take effect on the next Run.
    mode: AgentMode,

    /// Pinned goal set via `/goal` (injected into the per-turn execution_plan segment).
    goal: Option<String>,
    /// Whether the pinned goal has been marked completed.
    goal_completed: bool,
    /// How many times we've nudged the model to keep working a pinned goal
    /// after it tried to end with text-only while todos were still pending.
    goal_continue_nudges: u8,

    /// Runtime-owned task execution phase + active step + artifacts.
    /// Orthogonal to [`RunState`] (run lifetime).
    execution: ExecutionState,

    /// Deterministic file touch ledger for RollingSummary (PLAN-0016).
    file_ledger: crate::runtime::FileLedger,

    /// Incremental O(1)-per-tool-call loop detector for the active user turn.
    /// Reset whenever a new `Role::User` message is appended.
    loop_guard: LoopGuard,

    /// Per-Run cache of static disk instruction files (`agverse.md`, `AGENTS.md`,
    /// `.agverse/rules/*.md`) so multi-turn tool loops don't hit disk every turn.
    cached_disk_instructions: Option<context::CachedDiskInstructions>,

    /// Frozen Turn-0 Core Memory baseline kept in the Stable prefix so mid-Run
    /// `core_memory_append` / `core_memory_replace` updates never invalidate the
    /// provider KV-Cache (mid-Run deltas route to trailing `active_memory` until
    /// the next compaction boundary resets this baseline).
    baseline_core_memory: Option<String>,

    /// Per-Run cache of the latest `AutoInject` memory recall `(query, formatted_block)`
    /// so repeated tool turns under the same user message skip ONNX inference + SQLite search.
    cached_recall: Option<(String, String)>,

    /// Last stable prefix fingerprint — used to detect drift across turns.
    /// Initialized lazily on Turn 0 after `refresh_context_segments()` loads
    /// project instructions, avoiding false-positive drift on Run start.
    last_prefix_fingerprint: Option<String>,

    /// Cumulative cache hit/miss metrics across all turns of this Run.
    cache_metrics: CacheMetrics,
    /// Timestamp when the most recent turn ended.
    last_turn_end_time: Option<Instant>,

    /// Cached tool catalog to avoid rebuilding every turn.
    /// Stores (fingerprint, rendered_catalog_string).
    tool_catalog_cache: Option<(String, String)>,

    /// Last persisted requested skill list for this Run's session (avoids redundant DB writes).
    last_persisted_skills: Vec<String>,

    /// Path to the per-session context snapshot file for mid-turn persistence.
    /// Written after each assistant message to prevent data loss on disconnect.
    session_snapshot_path: Option<std::path::PathBuf>,

    /// Session persistence used to durably checkpoint the compacted model
    /// window at the moment compaction succeeds.
    session_manager: Option<Arc<crate::session::SessionManager>>,

    /// Monotonic generation for background snapshot writes. A newer save
    /// bumps this so an in-flight older write can skip its disk I/O and
    /// avoid clobbering a fresher snapshot. Set to `u64::MAX` on terminal
    /// persistence so no late mid-turn writer can regress a completed prompt.
    session_snapshot_gen: Arc<AtomicU64>,
    /// Serializes mid-turn snapshot commits, compaction checkpoints, and
    /// RunManager's terminal SQLite commit.
    session_snapshot_lock: Arc<std::sync::Mutex<()>>,
    /// Set whenever compaction modifies `context.messages` and cleared once
    /// that compacted `session_model_windows` checkpoint is durably written.
    model_window_dirty: Arc<AtomicBool>,

    /// Shared, read-only **full** transcript snapshot for persistence and
    /// side-channel `/btw` queries. Always the uncompressed conversation —
    /// never the compactable model window. Refreshed at turn boundaries;
    /// read via `RunHandle::context_snapshot()`.
    context_snapshot: Arc<RwLock<TranscriptSnapshot>>,

    /// Shared context usage breakdown for the Context Usage popover.
    /// Tracks the live **model window** (`context`), which may be compacted.
    usage_snapshot: Arc<RwLock<ContextUsageSnapshot>>,

    /// Shared compactable model window persisted independently from the full
    /// transcript so a later Run does not re-expand a compacted session.
    model_window_snapshot: Arc<RwLock<Vec<Message>>>,

    /// Immutable (w.r.t. compaction) full conversation transcript stored behind
    /// `Arc<Message>` so snapshot publication and background writers copy only
    /// refcounted pointers instead of megabytes of Strings.
    full_transcript: Vec<Arc<Message>>,

    /// O(1) rolling SHA-256 hasher over `full_transcript`, matching
    /// `SessionManager::transcript_prefix_sha256` byte-for-byte.
    transcript_hasher: crate::session::IncrementalTranscriptHasher,

    /// Images attached to the opening user turn (paste / file picker).
    /// Consumed when the Run starts and the user message is appended.
    pending_user_images: Vec<crate::types::ImageAttachment>,

    /// Optional shared workspace lease manager (read-parallel for Ask/Plan,
    /// write-exclusive for Build) preventing concurrent Direct chats on the
    /// same project root from corrupting each other's files.
    workspace_leases: Option<crate::channel::WorkspaceLeaseManager>,
}

impl Run {
    /// Construct a new Run (called by RunManager, not by users directly).
    pub(crate) fn new(
        id: RunId,
        session_id: Option<String>,
        prompt_id: Option<String>,
        brain: Arc<Brain>,
        model_config: ModelConfig,
        cmd_rx: mpsc::Receiver<RunCommand>,
        event_tx: mpsc::UnboundedSender<Envelope>,
        seq: Arc<AtomicU64>,
        working_dir: Option<String>,
        full_transcript: Vec<Arc<crate::types::Message>>,
        precomputed_hasher: Option<crate::session::IncrementalTranscriptHasher>,
        model_history: Vec<crate::types::Message>,
        mode: AgentMode,
        context_snapshot: Arc<RwLock<TranscriptSnapshot>>,
        usage_snapshot: Arc<RwLock<ContextUsageSnapshot>>,
        model_window_snapshot: Arc<RwLock<Vec<Message>>>,
        session_snapshot_gen: Arc<AtomicU64>,
        session_snapshot_lock: Arc<std::sync::Mutex<()>>,
        model_window_dirty: Arc<AtomicBool>,
        initial_goal: Option<String>,
        initial_goal_completed: bool,
        session_manager: Option<Arc<crate::session::SessionManager>>,
        scoped_tool_factory: Option<ScopedToolFactory>,
    ) -> anyhow::Result<Self> {
        let client = brain.build_client()?;
        let permission_policy = brain.build_permission_policy_for(
            session_id.clone(),
            working_dir.as_deref().map(std::path::PathBuf::from),
        );
        let recovery = brain.build_recovery();

        let identity = brain.identity_text();
        let max_context_tokens = model_config.max_context_tokens;
        let max_iterations = model_config.max_iterations;
        let max_run_tokens = brain.config.max_run_tokens.filter(|&limit| limit > 0);

        // Build the supervisor BEFORE the registry so we can inject it
        // into the ShellTool. The supervisor is owned by the Run, enforces the
        // native OS sandbox from LivePermissionStore, and cascades to subagents.
        let supervisor = Arc::new(Mutex::new(ProcessSupervisor::with_live_permissions(
            brain.live_permissions(),
        )));
        let working_dir_for_tool = working_dir.clone();
        let cancel_token = CancellationToken::new();
        let steering = SteeringController::new(cancel_token.clone());
        let approval_resolver = ApprovalResolver::new();
        let run_event_emit: RunEventEmit = {
            let event_tx = event_tx.clone();
            let seq = seq.clone();
            let run_id = id.clone();
            let session_id = session_id.clone();
            Arc::new(move |event, parent_call_id| {
                let _ = event_tx.send(Envelope {
                    seq: seq.fetch_add(1, Ordering::Relaxed),
                    event_id: uuid::Uuid::new_v4().to_string(),
                    run_id: run_id.clone(),
                    session_id: session_id.clone(),
                    turn_id: None,
                    parent_call_id,
                    ts: chrono::Utc::now(),
                    event,
                });
            })
        };

        // Skill discovery follows a stable workspace-scoped manager rather
        // than mutating the desktop process' global path precedence.
        let skill_manager =
            brain.skill_manager_for_workspace(working_dir.as_deref().map(std::path::Path::new))?;

        let mut registry = brain.build_tool_registry_with(
            mode,
            session_id.as_deref(),
            prompt_id.as_deref(),
            ExtraToolContext {
                approval_resolver: Some(approval_resolver.clone()),
                run_event_emit: Some(run_event_emit.clone()),
                supervisor: Some(supervisor.clone()),
                cancel_token: Some(cancel_token.clone()),
            },
        );
        if let Some(ref manager) = skill_manager {
            registry.remove_all(&[
                "skill_search",
                "skill_list_resources",
                "skill_read_resource",
                "skill_list",
                "skill_load",
                "skill_deactivate",
                "skill_reload",
                "skill_run_script",
            ]);
            crate::tools::skill::register_skill_tools(&mut registry, manager.clone());
            if mode == AgentMode::Build {
                crate::tools::skill::register_skill_script_tool(
                    &mut registry,
                    manager.clone(),
                    Some(supervisor.clone()),
                );
            }
        }
        // Replace the default ShellTool / ReplTool with supervised versions
        // (only present in Build mode — in other modes they were already removed)
        if mode == AgentMode::Build {
            registry.register(Box::new(crate::tools::shell::ShellTool::with_supervisor(
                supervisor.clone(),
                working_dir_for_tool.clone(),
            )));
            registry.register(Box::new(crate::tools::repl::ReplTool::with_supervisor(
                supervisor.clone(),
                working_dir_for_tool,
            )));
        }

        // Replace subagent tools with supervised + cancel-aware versions.
        if registry.has("subagent") {
            let available_tools: Vec<String> = registry
                .list_names()
                .into_iter()
                .map(|s| s.to_string())
                .collect();
            registry.remove_all(&["subagent", "subagents"]);
            crate::tools::subagent::register_subagent_tools(
                &mut registry,
                model_config.clone(),
                available_tools,
                session_manager.clone(),
                brain.permission_config().clone(),
                Some(supervisor.clone()),
                Some(cancel_token.clone()),
                0,
                skill_manager.clone(),
                Some(approval_resolver.clone()),
                Some(brain.todo_lists.clone()),
                Some(run_event_emit.clone()),
            );
        }
        let required_tool = scoped_tool_factory
            .and_then(|factory| factory(&mut registry, cancel_token.clone(), id.clone()));
        if let Some(ref name) = required_tool {
            anyhow::ensure!(
                registry.has(name),
                "required run-scoped tool '{name}' was not registered"
            );
        }

        let mut context = Context::new(&identity, max_context_tokens);

        // Segment 2: PRINCIPLES
        let perm_mode = format!("{:?}", permission_policy.mode());
        let principles = brain.principles_text_for(mode, &perm_mode);
        context.set_principles(&principles);

        // Segment 3: ENVIRONMENT — use working_dir if set, else process CWD
        let cwd = working_dir.clone().or_else(|| {
            std::env::current_dir()
                .ok()
                .and_then(|p| p.to_str().map(|s| s.to_string()))
        });
        let env_str = Context::build_environment_string(cwd.as_deref(), None, None);
        context.set_environment(&env_str);

        // Segment 4: TOOL CATALOG
        let tool_defs = registry.tool_definitions();
        let danger_map = build_danger_map(&tool_defs, &permission_policy);
        let tool_catalog = Context::build_tool_catalog_string(&tool_defs, &danger_map);
        context.set_tool_catalog(&tool_catalog);

        // Segment 3 (Stateless mode): seed static memory mode prompt into frozen prefix.
        {
            let mode = brain.memory_mode();
            if mode == crate::config::MemoryMode::Stateless {
                context.set_project_instructions(crate::prompt::memory_mode_prompt(&mode));
            }
        }

        let recovery_ctx = initial_recovery_context(&model_config);
        let hooks = brain.build_hooks();

        // Seed the canonical archive and compactable model window independently.
        // Reuse the precomputed rolling SHA-256 hasher when available (O(1) instead
        // of re-serializing megabytes of historical messages on every Run start).
        let transcript_hasher = match precomputed_hasher {
            Some(h) if h.count() == full_transcript.len() => h,
            _ => crate::session::IncrementalTranscriptHasher::from_arc_messages(&full_transcript)?,
        };
        let mut file_ledger = crate::runtime::FileLedger::new();
        file_ledger.seed_from_messages(&model_history);
        for msg in model_history {
            context.add(msg);
        }

        // Seed cross-Run idle timestamp from Brain so IdleExpired detects pauses
        // between separate user turns in the same session.
        let last_turn_end_time = session_id
            .as_deref()
            .and_then(|sid| brain.last_turn_at(sid));
        if let Some(ts) = last_turn_end_time {
            context.set_last_turn_timestamp(ts);
        }

        // Per-session context snapshot for mid-turn persistence.
        let session_snapshot_path = session_id
            .as_ref()
            .map(|sid| crate::paths::session_messages_snapshot_path(sid));

        // Restore persisted session-scoped active skills on resume (if not already loaded in memory).
        let mut last_persisted_skills = Vec::new();
        if let (Some(sid), Some(sm), Some(sess_mgr)) = (
            session_id.as_deref(),
            skill_manager.as_ref(),
            session_manager.as_ref(),
        ) {
            if let Ok(persisted) = sess_mgr.get_active_skills(sid) {
                if !persisted.is_empty() {
                    let mut mgr = sm.lock();
                    let _ = mgr.restore_session_skills(sid, &persisted);
                    last_persisted_skills = mgr.requested_skill_names_for(Some(sid));
                }
            }
        }

        // Seed shared snapshots so Context Usage / btw work before the first turn.
        // Persistence snapshot = full transcript; usage = live model window.
        // In production, `model_window_snapshot` stays empty until compaction
        // marks `model_window_dirty`, avoiding an extra full copy of `context`.
        *context_snapshot.write() = TranscriptSnapshot {
            messages: full_transcript.clone(),
            prefix_sha256: transcript_hasher.finalize_hex(),
        };
        *usage_snapshot.write() = context.usage_snapshot();
        #[cfg(test)]
        {
            *model_window_snapshot.write() = context.raw_messages().to_vec();
        }

        Ok(Self {
            id,
            session_id,
            prompt_id,
            brain,
            skill_manager,
            state: RunState::Created,
            context,
            client,
            registry,
            required_tool,
            permission_policy,
            hook_registry: hooks,
            recovery,
            recovery_ctx,
            context_processors: Vec::new(),
            tool_execution_mode: ToolExecutionMode::Parallel,
            cmd_rx,
            event_tx,
            seq,
            current_turn_id: None,
            cancel: cancel_token,
            supervisor,
            join_set: JoinSet::new(),
            steering,
            follow_up_queue: VecDeque::new(),
            approval_resolver,
            input_resolver: InputResolver::new(),
            working_dir,
            mode,
            max_iterations,
            max_run_tokens,
            run_tokens_used: 0,
            last_prefix_fingerprint: None,
            cache_metrics: CacheMetrics::default(),
            last_turn_end_time,
            tool_catalog_cache: None,
            last_persisted_skills,
            session_snapshot_path,
            session_manager,
            session_snapshot_gen,
            session_snapshot_lock,
            model_window_dirty,
            context_snapshot,
            usage_snapshot,
            model_window_snapshot,
            full_transcript,
            transcript_hasher,
            pending_user_images: Vec::new(),
            workspace_leases: None,
            goal: initial_goal,
            goal_completed: initial_goal_completed,
            goal_continue_nudges: 0,
            execution: ExecutionState::new(),
            file_ledger,
            loop_guard: LoopGuard::new(),
            cached_disk_instructions: None,
            baseline_core_memory: None,
            cached_recall: None,
        })
    }

    // ── Public accessors ──────────────────────────────────────────

    pub fn state(&self) -> RunState {
        self.state
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Attach images for the opening user turn (must be called before Start).
    pub fn set_pending_user_images(&mut self, images: Vec<crate::types::ImageAttachment>) {
        self.pending_user_images = images;
    }

    /// Attach a shared workspace lease manager for concurrency safety across
    /// multiple Runs targeting the same working directory.
    pub fn set_workspace_leases(&mut self, leases: crate::channel::WorkspaceLeaseManager) {
        self.workspace_leases = Some(leases);
    }

    pub fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    pub fn steering_controller(&self) -> SteeringController {
        self.steering.clone()
    }

    pub fn context_messages(&self) -> Vec<Message> {
        self.context.messages()
    }

    /// Append a real conversation message to both the full transcript and the
    /// compactable model window. Compaction must never call this — it only
    /// mutates `context.messages` in place.
    pub(crate) fn append_conversation(&mut self, msg: Message) {
        if msg.role == crate::types::Role::User {
            self.loop_guard = LoopGuard::new();
        }
        let shared = Arc::new(msg.clone());
        if let Err(e) = self.transcript_hasher.push(&shared) {
            tracing::warn!(error = %e, "incremental transcript hash update failed");
        }
        self.full_transcript.push(shared);
        self.context.add(msg);
    }

    /// Refresh shared snapshots at turn boundaries.
    ///
    /// - `context_snapshot` ← **full transcript** (canonical persist / UI resume)
    /// - `usage_snapshot` ← **live model window** (Context Usage ring)
    ///
    /// Dynamic system segments are reconstructed per turn and must never be
    /// written back as conversation history.
    pub(crate) fn refresh_context_snapshot(&self) {
        *self.context_snapshot.write() = TranscriptSnapshot {
            messages: self.full_transcript.clone(),
            prefix_sha256: self.transcript_hasher.finalize_hex(),
        };
        self.refresh_model_window_snapshot();
    }

    /// Refresh the compactable model-window views without cloning the full
    /// canonical transcript. Skips cloning `model_window_snapshot` in production
    /// unless compaction has marked `model_window_dirty` (saving one full copy
    /// of the live model window on every turn/tool boundary).
    pub(crate) fn refresh_model_window_snapshot(&self) {
        *self.usage_snapshot.write() = self.context.usage_snapshot();
        if cfg!(test) || self.model_window_dirty.load(Ordering::Acquire) {
            *self.model_window_snapshot.write() = self.context.raw_messages().to_vec();
        }
    }

    /// Refresh only the usage breakdown after dynamic segments change.
    /// Raw conversation messages are unchanged at that point, so copying the
    /// potentially large model window would add latency without new data.
    pub(crate) fn refresh_context_usage_snapshot(&self) {
        *self.usage_snapshot.write() = self.context.usage_snapshot();
    }

    /// Active plan items for this session (detached snapshot for read-only sync).
    pub(crate) fn session_todos(&self) -> Arc<parking_lot::Mutex<crate::todo::TodoList>> {
        Arc::new(parking_lot::Mutex::new(
            self.brain
                .todo_lists
                .active_list(self.session_id.as_deref()),
        ))
    }

    /// Emit TodoUpdated from the current plans snapshot.
    pub(crate) fn emit_plans_updated(&mut self) {
        let snap = self.brain.todo_lists.snapshot(self.session_id.as_deref());
        let items: Vec<crate::runtime::event::TodoItemPayload> = snap
            .items
            .iter()
            .map(|item| crate::runtime::event::TodoItemPayload {
                id: item.id.clone(),
                description: item.description.clone(),
                status: item.status.to_string(),
            })
            .collect();
        let parked: Vec<crate::runtime::event::ParkedPlanPayload> = snap
            .parked
            .iter()
            .map(|p| crate::runtime::event::ParkedPlanPayload {
                id: p.id.clone(),
                title: p.title.clone(),
                completed: p.completed,
                total: p.total,
                updated_at: p.updated_at.clone(),
                source_prompt_id: p.source_prompt_id.clone(),
            })
            .collect();
        let plans: Vec<crate::runtime::event::PlanDetailPayload> = snap
            .plans
            .iter()
            .map(|p| crate::runtime::event::PlanDetailPayload {
                id: p.id.clone(),
                title: p.title.clone(),
                status: p.status.clone(),
                source_prompt_id: p.source_prompt_id.clone(),
                updated_at: p.updated_at.clone(),
                items: p
                    .items
                    .iter()
                    .map(|item| crate::runtime::event::TodoItemPayload {
                        id: item.id.clone(),
                        description: item.description.clone(),
                        status: item.status.to_string(),
                    })
                    .collect(),
            })
            .collect();
        self.emit(crate::runtime::event::RunEvent::TodoUpdated {
            items,
            parked,
            plans,
            active_plan_id: snap.active_plan_id,
            active_plan_title: snap.active_plan_title,
        });
    }

    pub fn context_mut(&mut self) -> &mut Context {
        &mut self.context
    }

    /// The working directory for this Run (if set via worktree isolation).
    pub fn working_dir(&self) -> Option<&str> {
        self.working_dir.as_deref()
    }

    /// Access the per-Run approval resolver (used by RunManager for direct resolution).
    pub fn approval_resolver(&self) -> &ApprovalResolver {
        &self.approval_resolver
    }

    /// Access the per-Run clarification resolver (used by RunManager for direct resolution).
    pub fn input_resolver(&self) -> &InputResolver {
        &self.input_resolver
    }

    /// Access the shared ProcessSupervisor so RunManager can synchronously kill
    /// active child process groups on cancellation or application shutdown.
    pub fn supervisor(&self) -> Arc<Mutex<ProcessSupervisor>> {
        self.supervisor.clone()
    }

    // ── State machine helpers ─────────────────────────────────────

    fn transition(&mut self, to: RunState) {
        let from = self.state;
        self.state = to;
        let _ = self
            .event_tx
            .send(self.wrap(RunEvent::StateChanged { from, to }));
    }

    fn emit(&mut self, event: RunEvent) {
        // Broadcast to subscribers (stamped with seq + event_id).
        // Persistence is handled by a subscriber task in RunManager, so that
        // streaming events (which bypass emit()) are also logged.
        let _ = self.event_tx.send(self.wrap(event));
    }

    /// Stamp a [`RunEvent`] with a fresh `seq` + `event_id`, producing an
    /// [`Envelope`]. Safe to call from `&self` contexts (e.g. streaming)
    /// because `seq` is an `Arc<AtomicU64>`.
    fn wrap(&self, event: RunEvent) -> Envelope {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        Envelope {
            ts: chrono::Utc::now(),
            seq,
            event_id: uuid::Uuid::new_v4().to_string(),
            run_id: self.id.clone(),
            session_id: self.session_id.clone(),
            turn_id: self.current_turn_id.clone(),
            parent_call_id: None,
            event,
        }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        // RAII safety net: even if cancel_and_cleanup wasn't called,
        // this ensures no leaks.
        self.cancel.cancel();
        self.join_set.abort_all();
        // Kill all supervised processes
        self.supervisor.lock().kill_all();
        // approval_resolver.clear() is called above (resolvers get dropped error)
    }
}

/// Default directory for Run event logs.
pub(crate) fn default_runs_dir() -> String {
    crate::paths::get_runs_dir().to_string_lossy().into_owned()
}

// ── Helper functions ─────────────────────────────────────────────

fn build_danger_map(
    tools: &[crate::types::ToolDefinition],
    policy: &PermissionPolicy,
) -> HashMap<String, crate::permission::DangerLevel> {
    let mut map = HashMap::new();
    for tool in tools {
        let danger = policy.danger_level_for(&tool.function.name, "{}", None);
        map.insert(tool.function.name.clone(), danger);
    }
    map
}

fn build_iteration_limit_summary(context: &Context, max_iterations: usize) -> String {
    let messages = context.messages();

    let user_request = messages
        .iter()
        .rfind(|m| m.role == Role::User)
        .map(|m| m.content.as_deref().unwrap_or(""))
        .unwrap_or("your request");

    let mut tool_counts: HashMap<&str, usize> = HashMap::new();
    let mut total_tool_calls = 0;

    for msg in &messages {
        if msg.role == Role::Assistant {
            if let Some(ref calls) = msg.tool_calls {
                for call in calls {
                    *tool_counts.entry(&call.function.name).or_insert(0) += 1;
                    total_tool_calls += 1;
                }
            }
        }
    }

    let tool_summary: Vec<String> = tool_counts
        .iter()
        .map(|(name, count)| format!("  - {name}: {count} time(s)"))
        .collect();

    let mut msg = format!(
        "Reached the maximum number of steps ({max_iterations}) while working on: \"{user_request}\"\n\n",
    );

    if !tool_summary.is_empty() {
        msg.push_str(&format!("Tools used:\n{}\n\n", tool_summary.join("\n")));
    }

    if total_tool_calls == 0 {
        msg.push_str("No actions were taken. This may indicate a tool availability or model configuration issue.");
    } else {
        msg.push_str(&format!(
            "The task may be too complex for {max_iterations} steps. Try breaking it down or providing more specific instructions."
        ));
    }

    msg
}

pub(super) fn estimate_turn_tokens(
    cache_usage: &crate::types::CacheUsage,
    context_tokens: usize,
    text: &str,
    thinking: &str,
    tool_calls: &[crate::types::ToolCall],
) -> u64 {
    let input_tokens = if cache_usage.total() > 0 {
        cache_usage.total()
    } else {
        context_tokens as u64
    };
    let mut output_tokens = ((text.len() + thinking.len()) / 4) as u64;
    for tc in tool_calls {
        output_tokens = output_tokens
            .saturating_add(((tc.function.name.len() + tc.function.arguments.len()) / 4) as u64)
            .saturating_add(10);
    }
    input_tokens.saturating_add(output_tokens)
}

pub(super) fn build_token_budget_summary(context: &Context, used: u64, budget: u64) -> String {
    let messages = context.messages();
    let user_request = messages
        .iter()
        .rfind(|m| m.role == Role::User)
        .map(|m| m.content.as_deref().unwrap_or(""))
        .unwrap_or("your request");
    format!(
        "Reached the per-run token budget ({used} / {budget} tokens) while working on: \"{user_request}\". \
         Raise `max_run_tokens` in config.toml or break the task into smaller steps."
    )
}
pub type ScopedToolFactory =
    Arc<dyn Fn(&mut ToolRegistry, CancellationToken, RunId) -> Option<String> + Send + Sync>;

pub(super) fn initial_recovery_context(model_config: &ModelConfig) -> RecoveryContext {
    let max_output_tokens = model_config.max_tokens.unwrap_or(8_192) as usize;
    RecoveryContext::new(&model_config.model_id, max_output_tokens)
}

#[cfg(test)]
mod recovery_init_tests {
    use super::*;

    #[test]
    fn recovery_context_uses_output_max_tokens_not_context_window() {
        let mut cfg = ModelConfig::default();
        cfg.model_id = "claude-sonnet-4".to_string();
        cfg.max_context_tokens = 200_000;
        cfg.max_tokens = Some(16_384);
        let ctx = initial_recovery_context(&cfg);
        assert_eq!(ctx.max_tokens, 16_384);

        cfg.max_tokens = None;
        let ctx_default = initial_recovery_context(&cfg);
        assert_eq!(ctx_default.max_tokens, 8_192);
    }

    #[test]
    fn estimate_turn_tokens_prefers_provider_usage_and_counts_output() {
        let usage = crate::types::CacheUsage {
            hit_tokens: 1_000,
            miss_tokens: 500,
        };
        let total = estimate_turn_tokens(&usage, 9_999, "12345678", "1234", &[]);
        assert_eq!(total, 1_503);

        let fallback = estimate_turn_tokens(
            &crate::types::CacheUsage::default(),
            400,
            "12345678",
            "",
            &[],
        );
        assert_eq!(fallback, 402);
    }

    #[test]
    fn token_budget_summary_reports_used_and_limit() {
        let mut ctx = Context::new("sys", 8_192);
        ctx.add(Message::user("refactor the parser"));
        let msg = build_token_budget_summary(&ctx, 12_500, 10_000);
        assert!(msg.contains("12500 / 10000 tokens"));
        assert!(msg.contains("refactor the parser"));
    }
}
