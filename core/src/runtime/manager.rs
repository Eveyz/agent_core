//! RunManager — creates and tracks Runs, routes commands.
//!
//! The RunManager owns the shared [`Brain`] and a map of active [`Run`]s.
//! It is the primary interface for the frontend/CLI bridge layer.
//!
//! ## Lifecycle
//!
//! ```text
//! create_run() → RunId
//!   ├── command(run_id, Start)        → Run begins executing
//!   ├── command(run_id, Steer{...})   → Inject mid-run message
//!   ├── command(run_id, Cancel)       → Kill the run + all children
//!   └── subscribe(run_id)             → Get event stream
//! ```

use anyhow::{Context, Result};
use parking_lot::RwLock;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::{Mutex, broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::context::ContextUsageSnapshot;
use crate::mode::AgentMode;
use crate::permission::ApprovalChoice;
use crate::reflector::Reflector;
use crate::runtime::approval::ApprovalResolver;
use crate::runtime::brain::Brain;
use crate::runtime::command::{RunCommand, SteerEntry};
use crate::runtime::event::{Envelope, RunEvent, RunId};
use crate::runtime::event_log::EventLog;
use crate::runtime::input::{ClarificationAnswers, InputResolver};
use crate::runtime::intent::UserIntent;
use crate::runtime::run::{Run, ScopedToolFactory, TranscriptSnapshot, default_runs_dir};
use crate::runtime::state::RunState;
use crate::runtime::steering::{SteerAcceptError, SteeringController};
use crate::runtime::supervisor::ProcessSupervisor;
use crate::session::SessionManager;
use crate::types::{ImageAttachment, Message};

/// Capacity for the event broadcast channel per Run.
const EVENT_CHANNEL_CAPACITY: usize = 1024;

/// Capacity for the command channel per Run.
const COMMAND_CHANNEL_CAPACITY: usize = 64;

/// How long finished RunHandles without a newer session replacement stay queryable.
const FINISHED_RUN_RETENTION: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// Hard cap on retained finished RunHandles so long-lived processes bound memory.
const MAX_RETAINED_FINISHED_RUNS: usize = 32;

/// Number of recent serialized envelopes kept per active Run for lock-free/zero-I/O
/// hot frontend `replay_since` resync on broadcast lag.
const RECENT_EVENTS_RING_CAPACITY: usize = 512;

/// Minimum interval between automatic run-log retention sweeps (10 minutes).
#[cfg(not(test))]
const RUN_LOG_PRUNE_INTERVAL_SECS: u64 = 10 * 60;

fn maybe_schedule_run_log_prune() {
    #[cfg(not(test))]
    {
        static LAST_PRUNE_SECS: AtomicU64 = AtomicU64::new(0);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let prev = LAST_PRUNE_SECS.load(Ordering::Relaxed);
        if now.saturating_sub(prev) < RUN_LOG_PRUNE_INTERVAL_SECS {
            return;
        }
        if LAST_PRUNE_SECS
            .compare_exchange(prev, now, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        let dir = crate::paths::get_runs_dir();
        let spills_dir = crate::paths::global_tool_spills_dir();
        let subagents_dir = crate::paths::subagents_dir();
        tokio::task::spawn_blocking(move || {
            let removed = EventLog::prune_old_logs(
                &dir,
                crate::runtime::event_log::DEFAULT_MAX_RUN_LOG_FILES,
                crate::runtime::event_log::DEFAULT_MAX_RUN_LOG_TOTAL_BYTES,
            );
            if removed > 0 {
                tracing::info!(removed, path = %dir.display(), "pruned old run logs");
            }
            let spills_removed = EventLog::prune_old_files_by_suffix(
                &spills_dir,
                &[".txt"],
                200,
                100 * 1024 * 1024,
            );
            if spills_removed > 0 {
                tracing::info!(
                    removed = spills_removed,
                    path = %spills_dir.display(),
                    "pruned old global tool spills"
                );
            }
            let transcripts_removed = EventLog::prune_old_files_by_suffix(
                &subagents_dir,
                &[".transcript.json"],
                300,
                150 * 1024 * 1024,
            );
            if transcripts_removed > 0 {
                tracing::info!(
                    removed = transcripts_removed,
                    path = %subagents_dir.display(),
                    "pruned old subagent transcripts"
                );
            }
        });
    }
}

/// Arguments for [`RunManager::create_run_from`].
///
/// Slash strings must be parsed into [`UserIntent`] before they reach a Run.
pub struct CreateRunRequest {
    pub intent: UserIntent,
    pub session_id: Option<String>,
    pub working_dir: Option<String>,
    pub history: Vec<Message>,
    /// Optional zero-copy preloaded session transcript (`Arc<Message>` +
    /// precomputed rolling SHA-256 hasher) from `SessionManager::resume_messages_arc`.
    /// When set, supersedes `history` to eliminate repeated deep clones and
    /// full-transcript SHA-256 re-hashing on every turn.
    pub preloaded_history: Option<crate::session::LoadedSessionTranscript>,
    pub initial_goal: Option<String>,
    pub initial_goal_completed: bool,
    pub user_images: Vec<ImageAttachment>,
    pub existing_prompt_id: Option<String>,
    pub scoped_tool_factory: Option<ScopedToolFactory>,
}

impl CreateRunRequest {
    pub fn from_text(text: &str) -> Self {
        Self {
            intent: UserIntent::parse(text),
            session_id: None,
            working_dir: None,
            history: Vec::new(),
            preloaded_history: None,
            initial_goal: None,
            initial_goal_completed: false,
            user_images: Vec::new(),
            existing_prompt_id: None,
            scoped_tool_factory: None,
        }
    }
}

/// Result of [`RunManager::create_run`] / [`RunManager::create_run_with_workdir`].
///
/// `prompt_id` is the canonical `prompts` table id when a session is attached
/// and a [`SessionManager`] is configured. Clients (Tauri, CLI) must use this
/// for transcript rewind — never the ephemeral `run_id`.
#[derive(Debug, Clone)]
pub struct CreateRunResult {
    pub run_id: RunId,
    pub prompt_id: Option<String>,
}

/// A handle to an active (or recently completed) Run.
pub struct RunHandle {
    pub id: RunId,
    pub session_id: Option<String>,
    /// Canonical session prompt id (source of truth for rewind), if any.
    pub prompt_id: Option<String>,
    /// Sender for commands (Start, Pause, Cancel, Steer, Approve, etc.)
    cmd_tx: mpsc::Sender<RunCommand>,
    /// Broadcast sender for events. Subscribers call `.subscribe()` on this.
    /// Broadcast sender for events. Subscribers call `.subscribe()` on this.
    pub(crate) event_tx: broadcast::Sender<Envelope>,
    /// Single durable event mailbox. Steers publish acceptance here immediately
    /// instead of waiting for the interrupted turn to unwind.
    producer_tx: mpsc::UnboundedSender<Envelope>,
    /// The tokio task running the Run's loop.
    join_handle: Option<JoinHandle<()>>,
    /// Shared state for querying (read-only, updated by the Run task).
    state: Arc<RwLock<RunState>>,
    /// Timestamp when the Run reached a terminal state (set by the state mirror task).
    completed_at: Arc<RwLock<Option<std::time::Instant>>>,
    /// Per-Run approval resolver — resolved directly by `approve_tool`
    /// to avoid actor deadlock (bypassing the command channel).
    pub(crate) approval_resolver: ApprovalResolver,
    /// Per-Run clarification resolver — resolved directly by `answer_input`.
    pub(crate) input_resolver: InputResolver,
    /// CancellationToken — cancelled immediately on `cancel_run()` so that
    /// hot-path checks in collect_stream() and ToolOrchestrator respond
    /// without waiting for the next poll_commands() turn boundary.
    pub(crate) cancel_token: CancellationToken,
    /// Shared ProcessSupervisor for this Run so cancellation and app exit can
    /// synchronously kill active child process groups (shell/script/REPL).
    pub(crate) supervisor: Arc<parking_lot::Mutex<ProcessSupervisor>>,
    /// Wakeable mailbox used to interrupt a turn without ending the Run.
    pub(crate) steering: SteeringController,
    /// Shared context snapshot (refreshed by the Run at turn boundaries).
    context_snapshot: Arc<RwLock<TranscriptSnapshot>>,
    /// Shared context usage breakdown (refreshed with context_snapshot).
    usage_snapshot: Arc<RwLock<ContextUsageSnapshot>>,
    /// Compactable conversation window, distinct from the canonical transcript.
    #[allow(dead_code)] // retained by the handle; queried by regression tests
    model_window_snapshot: Arc<RwLock<Vec<Message>>>,
    /// Hot ring buffer of the most recent serialized `(seq, json_line)` envelopes
    /// for instant O(k) resync on broadcast lag without touching disk.
    recent_events: Arc<RwLock<VecDeque<(u64, String)>>>,
}

impl RunHandle {
    /// Send a command to the Run.
    pub fn command(&self, cmd: RunCommand) -> Result<()> {
        self.cmd_tx
            .try_send(cmd)
            .context("failed to send command to run (channel full or closed)")
    }

    /// Subscribe to the Run's event stream.
    pub fn subscribe(&self) -> broadcast::Receiver<Envelope> {
        self.event_tx.subscribe()
    }

    /// Current state of the Run (best-effort, may be slightly stale).
    pub fn state(&self) -> RunState {
        *self.state.read()
    }

    /// Whether the Run has finished (terminal state).
    pub fn is_done(&self) -> bool {
        self.state().is_terminal()
    }

    /// Instant when the Run reached a terminal state, if finished.
    pub fn completed_at(&self) -> Option<std::time::Instant> {
        *self.completed_at.read()
    }

    /// Best-effort read-only snapshot of the Run's current context messages.
    /// Refreshed at turn boundaries; may be slightly stale during a turn.
    /// Used by side-channel `/btw` queries that must not touch the main Run.
    pub fn context_snapshot(&self) -> Vec<Message> {
        self.context_snapshot
            .read()
            .messages
            .iter()
            .map(|m| (**m).clone())
            .collect()
    }

    /// Best-effort read-only context usage breakdown.
    pub fn usage_snapshot(&self) -> ContextUsageSnapshot {
        self.usage_snapshot.read().clone()
    }

    #[cfg(test)]
    fn model_window_snapshot(&self) -> Vec<Message> {
        self.model_window_snapshot.read().clone()
    }

    /// Wait for the Run's task to complete.
    pub async fn join(mut self) -> Result<()> {
        if let Some(handle) = self.join_handle.take() {
            handle.await.context("run task panicked")?;
        }
        Ok(())
    }
}

/// The RunManager — owns the Brain and tracks all active Runs.
pub struct RunManager {
    brain: Arc<Brain>,
    runs: Mutex<HashMap<RunId, RunHandle>>,
    /// Optional session store. When set, create_run allocates a canonical
    /// prompt row and terminal events persist the transcript against it.
    session_manager: Option<Arc<SessionManager>>,
    /// Optional shared workspace lease manager protecting concurrent Direct
    /// chats targeting the same project root.
    workspace_leases: Option<crate::channel::WorkspaceLeaseManager>,
    /// Most recently finished Run ID, used by DiffObserver when reflector is enabled.
    last_completed_run_id: Arc<parking_lot::Mutex<Option<RunId>>>,
}

impl RunManager {
    /// Create a RunManager from a loaded Config.
    pub fn new(brain: Brain) -> Self {
        Self {
            brain: Arc::new(brain),
            runs: Mutex::new(HashMap::new()),
            session_manager: None,
            workspace_leases: None,
            last_completed_run_id: Arc::new(parking_lot::Mutex::new(None)),
        }
    }

    /// Attach the shared session store so prompt lifecycle is owned here
    /// (Tauri, CLI, and eval all see the same prompt_id source of truth).
    pub fn with_session_manager(mut self, session_manager: Arc<SessionManager>) -> Self {
        self.session_manager = Some(session_manager);
        self
    }

    /// Attach a shared [`WorkspaceLeaseManager`](crate::channel::WorkspaceLeaseManager)
    /// so concurrent Runs in the same Direct project directory serialize writes
    /// cleanly while allowing read-only Ask/Plan and isolated worktrees in parallel.
    pub fn with_workspace_leases(
        mut self,
        workspace_leases: crate::channel::WorkspaceLeaseManager,
    ) -> Self {
        self.workspace_leases = Some(workspace_leases);
        self
    }

    /// Load config from a file and create a RunManager.
    pub fn load_config(path: &str) -> Result<Self> {
        let brain = Brain::load_config(path)?;
        Ok(Self::new(brain))
    }

    /// Access the shared Brain (for model switching, config queries, etc.)
    pub fn brain(&self) -> &Arc<Brain> {
        &self.brain
    }

    pub fn config(&self) -> &crate::config::Config {
        self.brain.config()
    }

    pub fn permissions(&self) -> crate::permission::PermissionConfig {
        self.brain.permissions().clone()
    }

    pub fn mcp_config(&self) -> &crate::mcp::McpConfig {
        self.brain.mcp_config()
    }

    pub fn todo_store(&self) -> &crate::todo::SessionPlanStore {
        self.brain.todo_store()
    }

    pub fn has_reflection_daemon(&self) -> bool {
        self.brain.has_reflection_daemon()
    }

    pub fn reflection_daemon(&self) -> Option<Arc<crate::memory::reflection::ReflectionDaemon>> {
        self.brain.reflection_daemon()
    }

    pub fn reflection_configured_enabled(&self) -> bool {
        self.brain.reflection_configured_enabled()
    }

    pub fn reflection_effective_model(&self) -> Option<&str> {
        self.brain.reflection_effective_model()
    }

    pub fn reflection_config_error(&self) -> Option<&str> {
        self.brain.reflection_config_error()
    }

    pub fn set_temperature(&mut self, val: f64) {
        Arc::make_mut(&mut self.brain).set_temperature(val);
    }

    pub fn set_max_tokens(&mut self, val: u32) {
        Arc::make_mut(&mut self.brain).set_max_tokens(val);
    }

    pub fn set_tool_execution_mode(&mut self, mode: crate::types::ToolExecutionMode) {
        Arc::make_mut(&mut self.brain).set_tool_execution_mode(mode);
    }

    pub fn set_permission_mode(&mut self, mode: crate::permission::PermissionMode) {
        Arc::make_mut(&mut self.brain).set_permission_mode(mode);
    }

    /// Look up the active (non-terminal) Run for a session and return a
    /// best-effort read-only snapshot of its context messages. Used by
    /// side-channel `/btw` queries that must not touch the main Run.
    pub async fn context_snapshot_for_session(&self, session_id: &str) -> Option<Vec<Message>> {
        let runs = self.runs.lock().await;
        for handle in runs.values() {
            if handle.session_id.as_deref() == Some(session_id) && !handle.is_done() {
                return Some(handle.context_snapshot());
            }
        }
        None
    }

    /// Full (uncompressed) conversation transcript for one Run. Safe to
    /// persist as the canonical session history — compaction never mutates it.
    /// Dynamic context segments are not included.
    pub async fn context_snapshot_for_run(&self, run_id: &str) -> Option<Vec<Message>> {
        self.runs
            .lock()
            .await
            .get(run_id)
            .map(RunHandle::context_snapshot)
    }

    /// Whether `session_id` currently has an active (non-terminal) Run.
    pub async fn has_active_run_for_session(&self, session_id: &str) -> bool {
        let runs = self.runs.lock().await;
        runs.values()
            .any(|h| h.session_id.as_deref() == Some(session_id) && !h.is_done())
    }

    /// Evict completed (terminal) Run handles for `session_id` so subsequent
    /// `context_usage_for_session` reads fall through to the freshly updated
    /// persisted model-window checkpoint (e.g. after idle `/compact`).
    pub async fn drop_completed_runs_for_session(&self, session_id: &str) {
        let mut runs = self.runs.lock().await;
        runs.retain(|_, h| !(h.session_id.as_deref() == Some(session_id) && h.is_done()));
    }

    /// Context usage for a session's most recent run.
    /// Prefers an active (non-terminal) run; falls back to a completed run
    /// that has not been reaped yet.
    pub async fn context_usage_for_session(
        &self,
        session_id: &str,
    ) -> Option<ContextUsageSnapshot> {
        let runs = self.runs.lock().await;
        let mut completed: Option<ContextUsageSnapshot> = None;
        for handle in runs.values() {
            if handle.session_id.as_deref() != Some(session_id) {
                continue;
            }
            if !handle.is_done() {
                return Some(handle.usage_snapshot());
            }
            completed = Some(handle.usage_snapshot());
        }
        completed
    }

    /// Context usage for a specific run.
    pub async fn context_usage_for_run(&self, run_id: &str) -> Option<ContextUsageSnapshot> {
        let runs = self.runs.lock().await;
        runs.get(run_id).map(RunHandle::usage_snapshot)
    }

    /// Estimate context usage from persisted session messages when no live
    /// Run exists (idle / resumed old sessions). Rebuilds a lightweight
    /// Context with identity + principles + tool catalog + conversation so
    /// the ring is not stuck at 0%.
    /// Estimate context usage for an idle/cold session without needing a live
    /// RunManager lock — safe to run inside `tokio::task::spawn_blocking`.
    pub fn estimate_usage_from_brain(
        brain: &Brain,
        max_context_tokens: usize,
        messages: &[Message],
    ) -> ContextUsageSnapshot {
        use crate::context::Context;
        use std::collections::HashMap;

        let mut ctx = Context::new(&brain.identity_text(), max_context_tokens);

        let perm = format!("{:?}", brain.build_permission_policy().mode());
        ctx.set_principles(&brain.principles_text(&perm));

        let registry = brain.build_tool_registry(brain.mode());
        let defs = registry.tool_definitions();
        ctx.set_tool_definitions_tokens(&defs);
        let empty_danger: HashMap<String, crate::permission::DangerLevel> = HashMap::new();
        let catalog = Context::build_tool_catalog_string(&defs, &empty_danger);
        ctx.set_tool_catalog(&catalog);

        for msg in messages {
            ctx.add(msg.clone());
        }
        ctx.usage_snapshot()
    }

    pub fn estimate_usage_from_messages(&self, messages: &[Message]) -> ContextUsageSnapshot {
        Self::estimate_usage_from_brain(self.brain(), self.current_max_context_tokens(), messages)
    }

    /// Idle / cold-session usage estimate using the same restore path as
    /// [`Self::create_run`]: prefer the compacted model-window checkpoint,
    /// falling back to the canonical transcript when none is valid.
    pub fn estimate_usage_for_persisted_session(
        &self,
        session_manager: &SessionManager,
        session_id: &str,
    ) -> ContextUsageSnapshot {
        let active_model_id = self
            .brain()
            .current_model_config()
            .map(|model| model.model_id)
            .unwrap_or_else(|_| "unknown".to_string());
        let messages =
            session_manager.model_context_messages_for_usage(session_id, &active_model_id);
        self.estimate_usage_from_messages(&messages)
    }

    /// Active model id used when restoring idle session usage / checkpoints.
    pub fn current_model_id(&self) -> String {
        self.brain()
            .current_model_config()
            .map(|model| model.model_id)
            .unwrap_or_else(|_| "unknown".to_string())
    }

    /// Resolved max context for the current default model (registry-aware).
    pub fn current_max_context_tokens(&self) -> usize {
        let brain = self.brain();
        let name = &brain.config.default_model;
        brain
            .config
            .get_model(name)
            .map(|m| m.max_context_tokens)
            .unwrap_or(crate::model_capabilities::DEFAULT_CONTEXT_TOKENS)
    }

    /// The current agent mode. New Runs inherit this mode.
    pub fn mode(&self) -> AgentMode {
        self.brain.mode()
    }

    /// Set the agent mode. Takes effect on the next Run — existing Runs
    /// keep their mode. The frontend should update its mode indicator
    /// after calling this.
    pub fn set_mode(&self, mode: AgentMode) {
        self.brain.set_mode(mode);
    }

    /// Create a new Run for a user request.
    ///
    /// Returns [`CreateRunResult`]. The Run starts in `Created` state — call
    /// `command(run_id, RunCommand::Start)` to begin execution.
    pub async fn create_run(
        &self,
        user_input: &str,
        session_id: Option<String>,
        history: Vec<crate::types::Message>,
    ) -> Result<CreateRunResult> {
        let mut request = CreateRunRequest::from_text(user_input);
        request.session_id = session_id;
        request.history = history;
        self.create_run_from(request).await
    }

    /// Create a Run with an isolated working directory (for worktree isolation).
    /// When `working_dir` is set, the Run's tools execute in that directory
    /// instead of the process CWD, allowing multiple concurrent Runs to work
    /// in separate git worktrees without file conflicts.
    ///
    /// `initial_goal` / `initial_goal_completed` seed a session-level pinned goal
    /// so follow-up messages (after Stop) still inject PRIMARY GOAL.
    pub async fn create_run_with_workdir(
        &self,
        user_input: &str,
        session_id: Option<String>,
        working_dir: Option<String>,
        history: Vec<crate::types::Message>,
        initial_goal: Option<String>,
        initial_goal_completed: bool,
    ) -> Result<CreateRunResult> {
        let mut request = CreateRunRequest::from_text(user_input);
        request.session_id = session_id;
        request.working_dir = working_dir;
        request.history = history;
        request.initial_goal = initial_goal;
        request.initial_goal_completed = initial_goal_completed;
        self.create_run_from(request).await
    }

    /// Create a Run with optional user image attachments for multimodal models.
    ///
    /// When `existing_prompt_id` is set, that prompt row is reused (caller already
    /// created it — e.g. to persist images under the prompt folder first).
    pub async fn create_run_with_workdir_and_images(
        &self,
        user_input: &str,
        session_id: Option<String>,
        working_dir: Option<String>,
        history: Vec<crate::types::Message>,
        initial_goal: Option<String>,
        initial_goal_completed: bool,
        user_images: Vec<crate::types::ImageAttachment>,
        existing_prompt_id: Option<String>,
        scoped_tool_factory: Option<super::run::ScopedToolFactory>,
    ) -> Result<CreateRunResult> {
        self.create_run_from(CreateRunRequest {
            intent: UserIntent::parse(user_input),
            session_id,
            working_dir,
            history,
            preloaded_history: None,
            initial_goal,
            initial_goal_completed,
            user_images,
            existing_prompt_id,
            scoped_tool_factory,
        })
        .await
    }

    /// Create a Run from a structured request. This is the external seam.
    pub async fn create_run_from(&self, request: CreateRunRequest) -> Result<CreateRunResult> {
        let CreateRunRequest {
            intent,
            session_id,
            working_dir,
            history,
            preloaded_history,
            initial_goal,
            initial_goal_completed,
            user_images,
            existing_prompt_id,
            scoped_tool_factory,
        } = request;
        let run_id = uuid::Uuid::new_v4().to_string();

        // Normalize history into shared `Arc<Message>` once (zero-copy when
        // supplied via `SessionManager::resume_messages_arc`).
        let (full_arc_history, precomputed_hasher): (
            Vec<Arc<Message>>,
            Option<crate::session::IncrementalTranscriptHasher>,
        ) = match preloaded_history {
            Some(loaded) => (loaded.messages, Some(loaded.hasher)),
            None => (history.into_iter().map(Arc::new).collect(), None),
        };

        // Canonical prompt row — sole source of truth for session rewind.
        let prompt_id: Option<String> = if let Some(pid) = existing_prompt_id {
            Some(pid)
        } else if let (Some(sid), Some(sm)) = (session_id.as_ref(), self.session_manager.as_ref()) {
            let sm = sm.clone();
            let sid = sid.clone();
            let model = self
                .brain
                .current_model_config()
                .map(|m| m.model_id.clone())
                .unwrap_or_else(|_| "unknown".to_string());
            let result = tokio::task::spawn_blocking(move || sm.create_prompt(&sid, &model))
                .await
                .context("create_prompt task failed")?
                .context("failed to create prompt")?;
            Some(result.0)
        } else {
            None
        };

        // Get the current model config
        let model_config = self.brain.current_model_config()?;
        let checkpoint_model_id = model_config.model_id.clone();
        let precomputed_full_hash = precomputed_hasher.as_ref().map(|h| h.finalize_hex());
        let model_history = if let (Some(session_id), Some(session_manager)) =
            (session_id.as_ref(), self.session_manager.as_ref())
        {
            let session_id = session_id.clone();
            let session_manager = session_manager.clone();
            let full_history = full_arc_history.clone();
            let active_model_id = checkpoint_model_id.clone();
            let precomputed = precomputed_full_hash.clone();
            match tokio::task::spawn_blocking(move || {
                session_manager.load_model_window_checkpoint_arc(
                    &session_id,
                    &full_history,
                    &active_model_id,
                    precomputed.as_deref(),
                )
            })
            .await
            {
                Ok(Ok(Some(checkpoint))) => checkpoint,
                Ok(Ok(None)) => full_arc_history.iter().map(|m| (**m).clone()).collect(),
                Ok(Err(error)) => {
                    tracing::warn!(%error, "failed to load model-window checkpoint");
                    full_arc_history.iter().map(|m| (**m).clone()).collect()
                }
                Err(error) => {
                    tracing::warn!(%error, "model-window checkpoint task failed");
                    full_arc_history.iter().map(|m| (**m).clone()).collect()
                }
            }
        } else {
            full_arc_history.iter().map(|m| (**m).clone()).collect()
        };

        // Create channels
        let (cmd_tx, cmd_rx) = mpsc::channel(COMMAND_CHANNEL_CAPACITY);
        // Producers write to one ordered mailbox. The writer persists each
        // envelope before publishing it to the lossy UI broadcast.
        let (producer_tx, mut producer_rx) = mpsc::unbounded_channel::<Envelope>();
        let (event_tx, _event_rx) = broadcast::channel(EVENT_CHANNEL_CAPACITY);

        // Shared state for external querying
        let shared_state = Arc::new(RwLock::new(RunState::Created));
        let completed_at = Arc::new(RwLock::new(None::<std::time::Instant>));

        // Monotonic per-Run sequence counter. Shared with the Run so that
        // RunCreated (seq 0) and the Run's own events form one sequence.
        let seq = Arc::new(AtomicU64::new(0));

        // Get the current mode from the brain
        let mode = self.brain.mode();

        // Shared context snapshot for side-channel `/btw` queries and terminal persistence.
        let context_snapshot = Arc::new(RwLock::new(TranscriptSnapshot::default()));
        let max_ctx = model_config.max_context_tokens;
        let usage_snapshot = Arc::new(RwLock::new(ContextUsageSnapshot::empty(max_ctx)));
        let model_window_snapshot = Arc::new(RwLock::new(Vec::<Message>::new()));
        let session_snapshot_gen = Arc::new(AtomicU64::new(0));
        let session_snapshot_lock = Arc::new(std::sync::Mutex::new(()));
        let model_window_dirty = Arc::new(AtomicBool::new(false));
        let recent_events = Arc::new(RwLock::new(VecDeque::<(u64, String)>::with_capacity(64)));

        // Create the Run
        let mut run = match Run::new(
            run_id.clone(),
            session_id.clone(),
            prompt_id.clone(),
            self.brain.clone(),
            model_config,
            cmd_rx,
            producer_tx.clone(),
            seq.clone(),
            working_dir,
            full_arc_history,
            precomputed_hasher,
            model_history,
            mode,
            context_snapshot.clone(),
            usage_snapshot.clone(),
            model_window_snapshot.clone(),
            session_snapshot_gen.clone(),
            session_snapshot_lock.clone(),
            model_window_dirty.clone(),
            initial_goal,
            initial_goal_completed,
            self.session_manager.clone(),
            scoped_tool_factory,
        ) {
            Ok(run) => run,
            Err(e) => {
                if let (Some(sm), Some(pid)) = (self.session_manager.as_ref(), prompt_id.as_ref()) {
                    let sm = sm.clone();
                    let pid = pid.clone();
                    let err = e.to_string();
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = sm.finish_prompt(
                            &pid,
                            "failed",
                            &serde_json::json!({ "setup_error": err }),
                        );
                    })
                    .await;
                }
                return Err(e);
            }
        };
        if !user_images.is_empty() {
            run.set_pending_user_images(user_images);
        }
        if let Some(ref leases) = self.workspace_leases {
            run.set_workspace_leases(leases.clone());
        }
        // Clone the approval resolver before spawning so we can store
        // it in the RunHandle for direct (non-command-channel) resolution.
        let approval_resolver = run.approval_resolver().clone();
        let input_resolver = run.input_resolver().clone();
        // Clone the cancel token and process supervisor so cancel_run() / shutdown_all()
        // can stop in-flight work and kill child process groups immediately without
        // waiting for the next poll_commands() cycle.
        let cancel_token = run.cancel_token();
        let supervisor = run.supervisor();
        let steering = run.steering_controller();

        let writer_run_id = run_id.clone();
        let writer_broadcast = event_tx.clone();
        let writer_cancel = cancel_token.clone();
        let writer_state = shared_state.clone();
        let writer_completed_at = completed_at.clone();
        let writer_snapshot = context_snapshot.clone();
        let writer_usage = usage_snapshot.clone();
        let writer_model_window = model_window_snapshot.clone();
        let writer_snapshot_gen = session_snapshot_gen.clone();
        let writer_snapshot_lock = session_snapshot_lock.clone();
        let writer_model_window_dirty = model_window_dirty.clone();
        let writer_recent_events = recent_events.clone();
        let writer_model_id = checkpoint_model_id.clone();
        let writer_sm = self.session_manager.clone();
        let writer_session_id = session_id.clone();
        let writer_prompt_id = prompt_id.clone();
        maybe_schedule_run_log_prune();
        // Dedicated blocking writer thread: keeps ALL synchronous JSONL file
        // I/O and terminal SQLite commits off Tokio async worker threads while
        // preserving strict arrival-order durability before UI broadcast.
        // Transient streaming deltas stay buffered in the 64KB BufWriter and
        // flush on non-transient events or every 250ms (hot ring is updated
        // synchronously for instant zero-I/O resync).
        let writer_handle = tokio::task::spawn_blocking(move || {
            const TRANSIENT_FLUSH_INTERVAL: std::time::Duration =
                std::time::Duration::from_millis(250);
            let mut event_log = EventLog::new(&writer_run_id, &default_runs_dir());
            let mut next_seq = 0u64;
            let mut batch: Vec<Envelope> = Vec::with_capacity(64);
            let mut stopped = false;
            let mut last_flush = std::time::Instant::now();

            while !stopped {
                let Some(first) = producer_rx.blocking_recv() else {
                    break;
                };
                batch.clear();
                batch.push(first);
                while batch.len() < 64 {
                    match producer_rx.try_recv() {
                        Ok(next) => batch.push(next),
                        Err(_) => break,
                    }
                }

                for mut env in batch.drain(..) {
                    // Arrival at this single mailbox defines lifecycle order.
                    env.seq = next_seq;
                    next_seq += 1;
                    let terminal_status = match &env.event {
                        RunEvent::RunCompleted { .. } => Some("completed"),
                        RunEvent::RunCancelled { .. } => Some("cancelled"),
                        RunEvent::RunFailed { .. } => Some("failed"),
                        _ => None,
                    };
                    let is_terminal = terminal_status.is_some();
                    // Flush immediately for lifecycle/tool/terminal events; coalesce
                    // high-frequency streaming deltas to at most one flush per 250ms
                    // (or 64KB buffer fill) so we avoid 1 write() syscall per token.
                    let should_flush = !EventLog::is_transient_stream_event(&env.event)
                        || last_flush.elapsed() >= TRANSIENT_FLUSH_INTERVAL;
                    let json_line = match event_log.append_returning_json(&env, should_flush) {
                        Ok(line) => {
                            if should_flush {
                                last_flush = std::time::Instant::now();
                            }
                            line
                        }
                        Err(error) => {
                            tracing::error!(run_id = %writer_run_id, %error, "event writer failed; stopping publication");
                            writer_cancel.cancel();
                            *writer_state.write() = RunState::Failed;
                            let mut done_at = writer_completed_at.write();
                            if done_at.is_none() {
                                *done_at = Some(std::time::Instant::now());
                            }
                            drop(done_at);
                            let _ = writer_broadcast.send(Envelope {
                                seq: next_seq,
                                event_id: uuid::Uuid::new_v4().to_string(),
                                run_id: writer_run_id.clone(),
                                session_id: env.session_id.clone(),
                                turn_id: env.turn_id.clone(),
                                parent_call_id: env.parent_call_id.clone(),
                                ts: chrono::Utc::now(),
                                event: RunEvent::RunFailed {
                                    error: format!("event log persistence failed: {error}"),
                                },
                            });
                            stopped = true;
                            break;
                        }
                    };

                    {
                        let mut ring = writer_recent_events.write();
                        if ring.len() >= RECENT_EVENTS_RING_CAPACITY {
                            ring.pop_front();
                        }
                        ring.push_back((env.seq, json_line));
                    }

                    // Persist transcript + finish prompt BEFORE broadcasting so
                    // CLI and Tauri both see a consistent prompts-table identity.
                    //
                    // Fence with `u64::MAX` + `writer_snapshot_lock` so no late
                    // mid-turn `save_session_snapshot` task can run after this
                    // commit and regress `prompts.status` back to `'running'`.
                    if let Some(status) = terminal_status {
                        writer_snapshot_gen.store(u64::MAX, Ordering::SeqCst);
                        let _snapshot_guard = writer_snapshot_lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let (Some(sm), Some(sid), Some(pid)) = (
                            writer_sm.as_ref(),
                            writer_session_id.as_ref(),
                            writer_prompt_id.as_ref(),
                        ) {
                            let snapshot = writer_snapshot.read().clone();
                            let dirty_window = writer_model_window_dirty.swap(false, Ordering::AcqRel);
                            if !snapshot.messages.is_empty() {
                                let persist_res = if dirty_window {
                                    let model_window = writer_model_window.read().clone();
                                    let precomputed = (!snapshot.prefix_sha256.is_empty())
                                        .then_some(snapshot.prefix_sha256.as_str());
                                    sm.save_canonical_transcript_and_checkpoint_arc(
                                        sid,
                                        &snapshot.messages,
                                        pid,
                                        &writer_model_id,
                                        &model_window,
                                        precomputed,
                                    )
                                } else {
                                    sm.save_canonical_transcript_for_prompt_arc(
                                        sid,
                                        &snapshot.messages,
                                        pid,
                                    )
                                };
                                if let Err(e) = persist_res {
                                    tracing::warn!(
                                        error = %e,
                                        "failed to persist canonical transcript on terminal event"
                                    );
                                }
                            }
                            if let Err(e) = sm.finish_prompt(pid, status, &serde_json::json!({})) {
                                tracing::warn!(error = %e, "failed to finish prompt");
                            }
                            let final_usage = writer_usage.read().clone();
                            if final_usage.used_tokens > 0 || !final_usage.segments.is_empty() {
                                let _ = sm.save_usage_snapshot(sid, &final_usage);
                            }
                        }
                    }

                    let _ = writer_broadcast.send(env);
                    if is_terminal {
                        if writer_sm.is_some()
                            && writer_session_id.is_some()
                            && writer_prompt_id.is_some()
                        {
                            // Durable copy is already persisted in SQLite + SessionManager's
                            // HotSessionCache (and EventLog .jsonl on disk). Release heavy
                            // snapshots on the retained terminal RunHandle so finished runs
                            // keep only tiny `usage_snapshot` metadata (~1 KB).
                            let mut snap = writer_snapshot.write();
                            snap.messages.clear();
                            snap.messages.shrink_to_fit();
                            snap.prefix_sha256.clear();
                            snap.prefix_sha256.shrink_to_fit();
                            drop(snap);

                            let mut mw = writer_model_window.write();
                            mw.clear();
                            mw.shrink_to_fit();
                            drop(mw);

                            let mut ring = writer_recent_events.write();
                            ring.clear();
                            ring.shrink_to_fit();
                        }
                        stopped = true;
                        break;
                    }
                }
            }
            let _ = event_log.flush();
        });
        let _ = writer_handle;

        // Emit RunCreated through the writer, so it is always present in the
        // durable trace even when no frontend subscriber exists yet.
        let _ = producer_tx.send(Envelope {
            seq: seq.fetch_add(1, Ordering::Relaxed),
            event_id: uuid::Uuid::new_v4().to_string(),
            run_id: run_id.clone(),
            session_id: session_id.clone(),
            turn_id: None,
            parent_call_id: None,
            ts: chrono::Utc::now(),
            event: RunEvent::RunCreated {
                id: run_id.clone(),
                session_id: session_id.clone(),
                prompt_id: prompt_id.clone(),
            },
        });

        // Continuous Learning: Diff Observer
        // Before starting a new run, we check if the user modified files that the previous run touched.
        if self.brain.reflector.is_some() {
            let prev_run_id = self.last_completed_run_id.lock().clone();
            if let Some(prev_run_id) = prev_run_id {
                let diffs =
                    crate::reflector::diff_observer::DiffObserver::check_for_diffs(&prev_run_id);
                if !diffs.is_empty() {
                    tracing::info!(
                        diff_count = diffs.len(),
                        "Diff Observer found manual edits to previous run's files"
                    );
                    if let Ok(client) = self.brain.build_client() {
                        crate::memory::diff_preference::DiffPreferenceEngine::spawn_analysis(
                            client,
                            diffs,
                            producer_tx.clone(),
                            seq.clone(),
                            run_id.clone(),
                        );
                    }
                }
            }
        }

        // Spawn the Run's task
        let intent_for_run = intent;
        let state_clone = shared_state.clone();
        let completed_at_clone = completed_at.clone();
        let event_tx_clone = event_tx.clone();
        let brain_for_reflect = self.brain.clone();
        let reflect_run_id = run_id.clone();
        let last_completed_run_id = self.last_completed_run_id.clone();
        let join_handle = tokio::spawn(async move {
            // We need to update shared_state as the Run progresses.
            // The Run owns its state internally, so we use a wrapper that
            // mirrors state changes via events.
            let mut rx = event_tx_clone.subscribe();
            let state_task = tokio::spawn(async move {
                loop {
                    let ev = match rx.recv().await {
                        Ok(ev) => ev,
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    };
                    if let RunEvent::StateChanged { to, .. } = &ev.event {
                        let mut g = state_clone.write();
                        *g = *to;
                        if to.is_terminal() {
                            let mut done_at = completed_at_clone.write();
                            if done_at.is_none() {
                                *done_at = Some(std::time::Instant::now());
                            }
                        }
                    }
                    if matches!(
                        ev.event,
                        RunEvent::RunCompleted { .. }
                            | RunEvent::RunCancelled { .. }
                            | RunEvent::RunFailed { .. }
                    ) {
                        let mut done_at = completed_at_clone.write();
                        if done_at.is_none() {
                            *done_at = Some(std::time::Instant::now());
                        }
                        break;
                    }
                }
            });

            run.run(intent_for_run).await;
            // The state mirror task will exit when it sees the terminal event.
            // Give it a moment to process the last event.
            let _ = state_task.await;
            // Wait for the single writer to durably append the terminal event.
            let _ = writer_handle.await;

            // Offline reflection: analyze the Run's event log for improvement
            // suggestions. Only runs if the Brain has a Reflector configured.
            if let Some(ref reflector) = brain_for_reflect.reflector {
                let log_path = std::path::PathBuf::from(default_runs_dir())
                    .join(format!("{reflect_run_id}.jsonl"));
                match Reflector::load_event_log(&log_path).await {
                    Ok(events) => {
                        crate::reflector::diff_observer::DiffObserver::take_snapshot(
                            &reflect_run_id,
                            &events,
                        );
                        let suggestions = reflector.analyze(&events);
                        for sug in &suggestions {
                            match reflector.apply(sug).await {
                                Ok(crate::reflector::SuggestionAction::Applied) => {
                                    tracing::info!(
                                        suggestion = %sug.id,
                                        target = %sug.target,
                                        "reflector auto-applied skill"
                                    );
                                }
                                Ok(crate::reflector::SuggestionAction::NeedsApproval(diff)) => {
                                    tracing::info!(
                                        suggestion = %sug.id,
                                        "reflector suggestion needs approval: {diff}"
                                    );
                                    tracing::info!(suggestion = %sug.id, %diff, "reflector approval queued outside completed Run lifecycle");
                                }
                                Ok(crate::reflector::SuggestionAction::Forbidden) => {
                                    tracing::debug!(
                                        suggestion = %sug.id,
                                        "reflector suggestion forbidden"
                                    );
                                }
                                Err(e) => {
                                    tracing::warn!(
                                        suggestion = %sug.id,
                                        "reflector apply error: {e}"
                                    );
                                }
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!("reflector failed to load event log: {e}");
                    }
                }
            }

            *last_completed_run_id.lock() = Some(reflect_run_id);
        });

        // Store the handle
        let handle = RunHandle {
            id: run_id.clone(),
            session_id,
            prompt_id: prompt_id.clone(),
            cmd_tx,
            event_tx,
            producer_tx,
            join_handle: Some(join_handle),
            state: shared_state,
            completed_at,
            approval_resolver,
            input_resolver,
            cancel_token,
            supervisor,
            steering,
            context_snapshot,
            usage_snapshot,
            model_window_snapshot,
            recent_events,
        };

        {
            let mut runs = self.runs.lock().await;
            prune_finished_handles(&mut runs, std::time::Instant::now());
            runs.insert(run_id.clone(), handle);
        }

        Ok(CreateRunResult { run_id, prompt_id })
    }

    /// Send a command to a specific Run.
    pub async fn command(&self, run_id: &str, cmd: RunCommand) -> Result<()> {
        let runs = self.runs.lock().await;
        let handle = runs
            .get(run_id)
            .with_context(|| format!("run '{run_id}' not found"))?;
        match cmd {
            RunCommand::Steer { steer_id, message } => {
                Self::enqueue_steer(handle, steer_id, message)
            }
            other => handle.command(other),
        }
    }

    /// Interrupt the active turn, inject a user steer, and continue the same Run.
    pub async fn steer_run(&self, run_id: &str, steer_id: String, message: String) -> Result<()> {
        let runs = self.runs.lock().await;
        let handle = runs
            .get(run_id)
            .with_context(|| format!("run '{run_id}' not found"))?;
        Self::enqueue_steer(handle, steer_id, message)
    }

    fn enqueue_steer(handle: &RunHandle, steer_id: String, message: String) -> Result<()> {
        anyhow::ensure!(
            !handle.state().is_terminal(),
            "run '{}' is already terminal",
            handle.id
        );
        let entry = SteerEntry {
            id: steer_id.clone(),
            message: RunCommand::steer_message(&message),
            raw_text: message.clone(),
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        };
        match handle.steering.accept(entry, |queue_depth| {
            handle.producer_tx.send(Envelope {
                seq: 0,
                event_id: uuid::Uuid::new_v4().to_string(),
                run_id: handle.id.clone(),
                session_id: handle.session_id.clone(),
                turn_id: None,
                parent_call_id: None,
                ts: chrono::Utc::now(),
                event: RunEvent::SteerQueued {
                    steer_id,
                    message,
                    queue_depth,
                },
            })
        }) {
            Ok(_) => Ok(()),
            Err(SteerAcceptError::Closed) => {
                anyhow::bail!("run '{}' no longer accepts steers", handle.id)
            }
            Err(SteerAcceptError::Publish(_)) => {
                anyhow::bail!("run '{}' event mailbox is closed", handle.id)
            }
        }
    }

    /// Subscribe to a Run's event stream.
    pub async fn subscribe(&self, run_id: &str) -> Result<broadcast::Receiver<Envelope>> {
        let runs = self.runs.lock().await;
        let handle = runs
            .get(run_id)
            .with_context(|| format!("run '{run_id}' not found"))?;
        Ok(handle.subscribe())
    }

    /// Get the current state of a Run.
    pub async fn run_state(&self, run_id: &str) -> Result<RunState> {
        let runs = self.runs.lock().await;
        let handle = runs
            .get(run_id)
            .with_context(|| format!("run '{run_id}' not found"))?;
        Ok(handle.state())
    }

    /// List all active Run IDs.
    pub async fn list_runs(&self) -> Vec<RunId> {
        self.runs.lock().await.keys().cloned().collect()
    }

    /// Cancel a specific Run.
    ///
    /// **Two-phase cancellation**: (1) the CancellationToken is cancelled and
    /// all supervised child process groups are killed synchronously, so hot-path
    /// checks in `collect_stream()`, `ToolOrchestrator`, and active shell/script/REPL
    /// processes terminate immediately without waiting for `poll_commands()`.
    /// (2) `RunCommand::Cancel` is queued so the Run transitions cleanly to
    /// `RunCancelled` and runs cleanup.
    pub async fn cancel_run(&self, run_id: &str) -> Result<()> {
        let runs = self.runs.lock().await;
        let handle = runs
            .get(run_id)
            .with_context(|| format!("run '{run_id}' not found"))?;
        // Fast path: set the token and kill active child process groups synchronously.
        handle.cancel_token.cancel();
        handle.supervisor.lock().kill_all();
        if handle.is_done() {
            return Ok(());
        }
        // Slow path: queue the command for proper state transition.
        handle.command(RunCommand::Cancel)
    }

    /// Cancel all active (non-terminal) Runs belonging to `session_id`.
    ///
    /// Used when a UI session aborts before `run_id` has been populated (e.g.
    /// clicking Stop / pressing Esc immediately after sending) so parallel Runs
    /// in other sessions are never disturbed.
    pub async fn cancel_runs_for_session(&self, session_id: &str) -> usize {
        let runs = self.runs.lock().await;
        let mut cancelled = 0usize;
        for handle in runs.values() {
            if handle.session_id.as_deref() == Some(session_id) && !handle.is_done() {
                handle.cancel_token.cancel();
                handle.supervisor.lock().kill_all();
                let _ = handle.command(RunCommand::Cancel);
                cancelled += 1;
            }
        }
        cancelled
    }

    /// Cancel all active Runs (used on unscoped abort or app shutdown).
    pub async fn cancel_all(&self) {
        let runs = self.runs.lock().await;
        for handle in runs.values() {
            // Fast path: cancel the token and kill child process groups immediately.
            handle.cancel_token.cancel();
            handle.supervisor.lock().kill_all();
            // Slow path: queue the command for state transition.
            let _ = handle.command(RunCommand::Cancel);
        }
    }

    /// Gracefully cancel and tear down all active Runs on application exit.
    ///
    /// Cancels all tokens, kills all supervised process groups synchronously,
    /// allows up to 1 second total for active Run tasks to unwind cleanly (dropping
    /// in-flight tool/MCP futures), then aborts any remaining tasks and runs a
    /// final process-group cleanup sweep.
    pub async fn shutdown_all(&self) {
        let (handles, supervisors): (
            Vec<JoinHandle<()>>,
            Vec<Arc<parking_lot::Mutex<ProcessSupervisor>>>,
        ) = {
            let mut runs = self.runs.lock().await;
            let mut join_handles = Vec::new();
            let mut sups = Vec::new();
            for handle in runs.values_mut() {
                handle.cancel_token.cancel();
                handle.supervisor.lock().kill_all();
                let _ = handle.command(RunCommand::Cancel);
                sups.push(handle.supervisor.clone());
                if let Some(jh) = handle.join_handle.take() {
                    join_handles.push(jh);
                }
            }
            (join_handles, sups)
        };

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
        for mut jh in handles {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                jh.abort();
                continue;
            }
            if tokio::time::timeout(remaining, &mut jh).await.is_err() {
                jh.abort();
            }
        }

        for sup in supervisors {
            sup.lock().kill_all();
        }
    }

    /// Resolve a pending approval directly through the per-Run resolver.
    ///
    /// This bypasses the command channel to avoid actor deadlock: when a
    /// Run is blocked inside `run_turn()` waiting for an approval oneshot,
    /// it cannot process `RunCommand::Approve` from its command channel.
    /// By resolving the `ApprovalResolver` directly (shared via `RunHandle`),
    /// we wake the waiting oneshot without touching the command channel.
    ///
    /// Returns `true` if the approval was found and resolved.
    pub async fn resolve_approval(
        &self,
        run_id: Option<&str>,
        prompt_id: &str,
        choice: ApprovalChoice,
    ) -> bool {
        let runs = self.runs.lock().await;
        if let Some(id) = run_id {
            if let Some(handle) = runs.get(id) {
                return handle.approval_resolver.resolve(prompt_id, choice);
            }
        } else {
            for handle in runs.values() {
                if handle.approval_resolver.resolve(prompt_id, choice.clone()) {
                    return true;
                }
            }
        }
        false
    }

    /// Resolve a pending clarification directly through the per-Run resolver.
    ///
    /// Same deadlock-avoidance rationale as [`Self::resolve_approval`].
    pub async fn resolve_input(
        &self,
        run_id: Option<&str>,
        prompt_id: &str,
        answers: ClarificationAnswers,
    ) -> bool {
        let runs = self.runs.lock().await;
        if let Some(id) = run_id {
            if let Some(handle) = runs.get(id) {
                return handle.input_resolver.resolve(prompt_id, answers);
            }
        } else {
            for handle in runs.values() {
                if handle.input_resolver.resolve(prompt_id, answers.clone()) {
                    return true;
                }
            }
        }
        false
    }

    /// Remove completed Runs from the tracking map (garbage collection).
    pub async fn reap_completed(&self) -> usize {
        let mut runs = self.runs.lock().await;
        let before = runs.len();
        runs.retain(|_, h| !h.is_done());
        before - runs.len()
    }

    /// List all Run IDs that have persisted event logs (for replay/fork).
    pub fn list_logged_runs(&self) -> Result<Vec<RunId>> {
        let dir = crate::paths::get_runs_dir();
        EventLog::list_runs(&dir.to_string_lossy())
    }

    /// Load a persisted Run's event log for replay.
    pub fn load_run_log(&self, run_id: &str) -> Result<Vec<Envelope>> {
        let path = crate::paths::get_runs_dir().join(format!("{run_id}.jsonl"));
        EventLog::load(&path)
    }

    /// Replay envelopes with `seq > from_seq` from a Run's log (resync).
    ///
    /// Used by the frontend to recover events lost to broadcast lag (B2).
    pub fn replay_since(&self, run_id: &str, from_seq: u64) -> Result<Vec<Envelope>> {
        let path = crate::paths::get_runs_dir().join(format!("{run_id}.jsonl"));
        EventLog::replay_since(&path, from_seq)
    }

    /// Try to satisfy `replay_since` directly from the live Run's hot in-memory
    /// serialized ring buffer (zero disk I/O, zero JSON parsing). Returns `None`
    /// when the Run is evicted or `from_seq` falls before the ring's oldest entry.
    pub async fn try_replay_recent_raw(
        &self,
        run_id: &str,
        from_seq: u64,
    ) -> Option<Vec<String>> {
        let ring_arc = {
            let runs = self.runs.lock().await;
            runs.get(run_id)?.recent_events.clone()
        };
        let ring = ring_arc.read();
        let oldest = ring.front()?.0;
        let newest = ring.back()?.0;
        if newest <= from_seq {
            return Some(Vec::new());
        }
        if oldest <= from_seq.saturating_add(1) {
            return Some(
                ring.iter()
                    .filter(|(seq, _)| *seq > from_seq)
                    .map(|(_, line)| line.clone())
                    .collect(),
            );
        }
        None
    }

    /// Non-blocking raw JSON line replay (hot ring buffer first, then
    /// `spawn_blocking` streaming JSONL fallback across rotated backups).
    pub async fn replay_since_raw(&self, run_id: &str, from_seq: u64) -> Result<Vec<String>> {
        if let Some(cached) = self.try_replay_recent_raw(run_id, from_seq).await {
            return Ok(cached);
        }
        let path = crate::paths::get_runs_dir().join(format!("{run_id}.jsonl"));
        tokio::task::spawn_blocking(move || EventLog::replay_raw_lines_since(&path, from_seq))
            .await
            .context("replay_since_raw task failed")?
    }

    /// Switch the active model for future Runs.
    pub fn switch_model(&mut self, name: &str) -> Result<()> {
        let brain_mut = Arc::make_mut(&mut self.brain);
        brain_mut.switch_model(name)
    }

    /// Update the active configuration.
    pub fn update_config(&mut self, config: crate::config::Config) -> Result<()> {
        let brain_mut = Arc::make_mut(&mut self.brain);
        brain_mut.update_config(config);
        Ok(())
    }

    /// Return the shared live permission store backing this RunManager.
    pub fn live_permissions(&self) -> Arc<crate::permission::LivePermissionStore> {
        self.brain.live_permissions()
    }

    /// Configure the on-disk `config.toml` path for persistent permission rules.
    pub fn set_config_path(&self, path: std::path::PathBuf) {
        self.brain.set_config_path(path);
    }
}

/// Prune terminal `RunHandle`s from the in-memory tracking map so long-lived
/// Desktop/Gateway processes never accumulate unbounded `context_snapshot`s.
///
/// Retains:
/// - All non-terminal runs.
/// - Up to the latest finished run per `session_id`, OR finished `< 5 mins` ago,
///   capped at `MAX_RETAINED_FINISHED_RUNS` (32) finished runs total (newest first).
fn prune_finished_handles(runs: &mut HashMap<RunId, RunHandle>, now: std::time::Instant) {
    let mut latest_per_session: HashMap<String, (std::time::Instant, RunId)> = HashMap::new();
    let mut finished: Vec<(RunId, Option<String>, std::time::Instant)> = Vec::new();

    for (id, handle) in runs.iter() {
        if !handle.is_done() {
            continue;
        }
        let done_at = handle.completed_at().unwrap_or(now);
        if let Some(ref sid) = handle.session_id {
            match latest_per_session.get(sid) {
                Some((prev_at, prev_id))
                    if (*prev_at > done_at) || (*prev_at == done_at && prev_id > id) => {}
                _ => {
                    latest_per_session.insert(sid.clone(), (done_at, id.clone()));
                }
            }
        }
        finished.push((id.clone(), handle.session_id.clone(), done_at));
    }

    if finished.is_empty() {
        return;
    }

    let mut eligible: Vec<(RunId, bool, std::time::Instant)> = Vec::new();
    let mut drop_ids: Vec<RunId> = Vec::new();
    for (id, sid, done_at) in finished {
        let is_latest_for_session = sid
            .as_ref()
            .and_then(|s| latest_per_session.get(s))
            .is_some_and(|(_, best_id)| best_id == &id);
        let is_recent = now.saturating_duration_since(done_at) < FINISHED_RUN_RETENTION;
        if is_latest_for_session || is_recent {
            eligible.push((id, is_latest_for_session, done_at));
        } else {
            drop_ids.push(id);
        }
    }

    if eligible.len() > MAX_RETAINED_FINISHED_RUNS {
        eligible.sort_by(|a, b| {
            b.2.cmp(&a.2)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| b.0.cmp(&a.0))
        });
        for (id, _, _) in eligible.drain(MAX_RETAINED_FINISHED_RUNS..) {
            drop_ids.push(id);
        }
    }

    for id in drop_ids {
        runs.remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn test_config() -> Config {
        test_config_with_base_url("http://127.0.0.1:1")
    }

    fn test_config_with_base_url(base_url: &str) -> Config {
        let toml = format!(
            r#"
default_model = "test/default"

[memory]
mode = "stateless"
embedding_enabled = false

[providers.test]
name = "test"
base_url = "{base_url}"
api_key = "sk-test"
max_context_tokens = 100000

[providers.test.models]
default = {{ model_id = "mock", max_context_tokens = 100000 }}
"#
        );
        let mut config: Config = toml::from_str(&toml).unwrap();
        config.rebuild_models();
        config
    }

    /// Build a transcript above the 80% compaction threshold (~80k tokens @ 100k max).
    fn oversized_transcript_for_compaction() -> Vec<Message> {
        let payload = "w ".repeat(5_000);
        let mut full = Vec::with_capacity(20);
        for i in 0..8 {
            full.push(Message::user(&format!("task-{i} {payload}")));
            full.push(Message::assistant(&format!("answer-{i} {payload}")));
        }
        full
    }

    #[tokio::test]
    async fn create_run_returns_id() {
        let brain = Brain::from_config(test_config()).unwrap();
        let manager = RunManager::new(brain);
        let run_id = manager
            .create_run("hello", None, vec![])
            .await
            .unwrap()
            .run_id;
        assert!(!run_id.is_empty());
    }

    #[tokio::test]
    async fn create_run_restores_compacted_model_window_instead_of_full_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let storage = crate::memory::storage::Storage::new(
            dir.path().join("memory.db").to_string_lossy().as_ref(),
        )
        .unwrap();
        let session_manager = Arc::new(SessionManager::new(storage));
        let full = vec![
            Message::user("old user"),
            Message::assistant("old assistant"),
            Message::user("recent user"),
            Message::assistant("recent assistant"),
        ];
        let session_id = session_manager.save(None, &full, "/tmp", "mock").unwrap();
        session_manager
            .save_model_window_checkpoint(&session_id, "mock", &full, &full[2..])
            .unwrap();

        let brain = Brain::from_config(test_config()).unwrap();
        let manager = RunManager::new(brain).with_session_manager(session_manager);
        let run_id = manager
            .create_run("next", Some(session_id), full)
            .await
            .unwrap()
            .run_id;
        let runs = manager.runs.lock().await;
        let window = runs.get(&run_id).unwrap().model_window_snapshot();

        assert_eq!(window.len(), 2);
        assert_eq!(
            window[0].content.as_deref(),
            Some("recent user"),
            "the next Run must not re-expand the canonical transcript"
        );
    }

    #[test]
    fn idle_usage_estimate_prefers_compacted_model_window() {
        let dir = tempfile::tempdir().unwrap();
        let storage = crate::memory::storage::Storage::new(
            dir.path().join("memory.db").to_string_lossy().as_ref(),
        )
        .unwrap();
        let session_manager = SessionManager::new(storage);
        let payload = "w ".repeat(5_000);
        let old_user = format!("old {payload}");
        let old_assistant = format!("old reply {payload}");
        let full = vec![
            Message::user(&old_user),
            Message::assistant(&old_assistant),
            Message::user("recent user"),
            Message::assistant("recent assistant"),
        ];
        let session_id = session_manager.save(None, &full, "/tmp", "mock").unwrap();
        session_manager
            .save_model_window_checkpoint(&session_id, "mock", &full, &full[2..])
            .unwrap();

        let brain = Brain::from_config(test_config()).unwrap();
        let manager = RunManager::new(brain);

        let full_estimate = manager.estimate_usage_from_messages(&full);
        let idle_estimate =
            manager.estimate_usage_for_persisted_session(&session_manager, &session_id);

        assert!(
            idle_estimate.used_tokens < full_estimate.used_tokens,
            "idle usage must track the compacted window, not the full transcript \
             (idle={}, full={})",
            idle_estimate.used_tokens,
            full_estimate.used_tokens
        );
        assert!(
            idle_estimate.conversation_tokens < full_estimate.conversation_tokens,
            "conversation bucket should shrink with the model window"
        );
    }

    #[test]
    fn idle_usage_includes_messages_appended_after_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let storage = crate::memory::storage::Storage::new(
            dir.path().join("memory.db").to_string_lossy().as_ref(),
        )
        .unwrap();
        let session_manager = SessionManager::new(storage);
        let full = vec![
            Message::user("old user"),
            Message::assistant("old assistant"),
            Message::user("recent user"),
            Message::assistant("recent assistant"),
        ];
        let session_id = session_manager.save(None, &full, "/tmp", "mock").unwrap();
        session_manager
            .save_model_window_checkpoint(&session_id, "mock", &full, &full[2..])
            .unwrap();

        let follow_up = "brand-new follow-up after compact";
        let mut extended = full.clone();
        extended.push(Message::user(follow_up));
        session_manager
            .save_canonical_transcript(&session_id, &extended)
            .unwrap();

        let brain = Brain::from_config(test_config()).unwrap();
        let manager = RunManager::new(brain);
        let messages = session_manager.model_context_messages_for_usage(&session_id, "mock");

        assert_eq!(
            messages.len(),
            3,
            "compacted window + post-checkpoint message"
        );
        assert_eq!(messages[0].content.as_deref(), Some("recent user"));
        assert_eq!(messages[2].content.as_deref(), Some(follow_up));

        let idle = manager.estimate_usage_for_persisted_session(&session_manager, &session_id);
        let window_only = manager.estimate_usage_from_messages(&full[2..]);
        assert!(
            idle.conversation_tokens > window_only.conversation_tokens,
            "idle usage must include turns appended after the checkpoint"
        );
    }

    #[tokio::test]
    async fn compaction_checkpoint_is_durable_before_terminal_and_prevents_next_run_reexpansion() {
        use crate::eval::mock_llm::{MockScript, MockStep, start_mock_server};

        let summary_json =
            r#"{"goal":"test","decisions":[],"files":{},"errors_open":[],"facts":[],"notes":[]}"#;
        let mock = start_mock_server(MockScript {
            steps: vec![
                // 1. Fast LLM summary response for first_run's `maybe_compact`.
                MockStep::Text {
                    text: summary_json.into(),
                    cache_hit: 0,
                    cache_miss: 0,
                },
                // 2. Hold first_run's model turn open so the test deterministically
                //    observes the live (pre-terminal) compaction checkpoint before
                //    cancelling first_run.
                MockStep::DelayedText {
                    text: "done".into(),
                    delay_ms: 5_000,
                },
                // 3. Fast completion for second_run after resuming the compacted window.
                MockStep::Text {
                    text: "done".into(),
                    cache_hit: 0,
                    cache_miss: 0,
                },
            ],
        })
        .await
        .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let storage = crate::memory::storage::Storage::new(
            dir.path().join("memory.db").to_string_lossy().as_ref(),
        )
        .unwrap();
        let session_manager = Arc::new(SessionManager::new(storage));
        let full = oversized_transcript_for_compaction();
        let full_message_count = full.len();
        let session_id = session_manager.save(None, &full, "/tmp", "mock").unwrap();
        let brain = Brain::from_config(test_config_with_base_url(&mock.base_url)).unwrap();
        let manager = RunManager::new(brain).with_session_manager(session_manager.clone());
        assert_eq!(manager.current_max_context_tokens(), 100_000);
        assert!(
            manager.estimate_usage_from_messages(&full).used_tokens >= 80_000,
            "fixture must begin above the active model's 80% threshold"
        );
        let first_run = manager
            .create_run("compact now", Some(session_id.clone()), full.clone())
            .await
            .unwrap()
            .run_id;
        assert!(
            manager
                .context_usage_for_run(&first_run)
                .await
                .unwrap()
                .used_tokens
                >= 80_000,
            "the actual Run must begin above its 80% threshold"
        );
        let mut checkpoint_full = full.clone();
        checkpoint_full.push(Message::user_with_model("compact now", "mock"));
        manager
            .command(&first_run, RunCommand::Start)
            .await
            .unwrap();

        let checkpoint_result = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            loop {
                if let Some((source_len, window_len)) = session_manager
                    .model_window_checkpoint_shape(&session_id)
                    .unwrap()
                    && source_len == checkpoint_full.len()
                    && window_len < checkpoint_full.len()
                {
                    break session_manager
                        .load_model_window_checkpoint(&session_id, &checkpoint_full, "mock")
                        .unwrap()
                        .unwrap();
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
        })
        .await;
        let checkpoint = match checkpoint_result {
            Ok(checkpoint) => checkpoint,
            Err(error) => {
                let shape = session_manager
                    .model_window_checkpoint_shape(&session_id)
                    .unwrap();
                let runs = manager.runs.lock().await;
                let handle = runs.get(&first_run).unwrap();
                panic!(
                    "compaction must be durable before the model request completes: {error}; \
                     state={:?}, checkpoint={shape:?}, window_len={}, used_tokens={}",
                    handle.state(),
                    handle.model_window_snapshot().len(),
                    handle.usage_snapshot().used_tokens,
                );
            }
        };
        assert!(checkpoint.len() < full.len());
        let resumed = session_manager.resume(&session_id).unwrap().unwrap();
        let resumed_full = resumed.messages;
        assert_eq!(
            resumed_full.len(),
            checkpoint_full.len(),
            "the canonical source referenced by the checkpoint must already be durable"
        );
        assert_eq!(
            resumed.prompts.last().map(|prompt| prompt.status.as_str()),
            Some("running"),
            "a live compaction checkpoint must not finish the prompt"
        );
        assert!(
            session_manager
                .get_meta(&session_id)
                .unwrap()
                .unwrap()
                .end_time
                .is_none(),
            "a live compaction checkpoint must not end the session"
        );

        let second_run = manager
            .create_run("next", Some(session_id), resumed_full)
            .await
            .unwrap()
            .run_id;
        let mut second_events = manager.subscribe(&second_run).await.unwrap();
        {
            let runs = manager.runs.lock().await;
            let second = runs.get(&second_run).unwrap();
            assert!(second.model_window_snapshot().len() < full_message_count);
            assert!(
                second.usage_snapshot().used_tokens < 80_000,
                "the next Run should wait for the active model's 80% threshold"
            );
        }
        manager
            .command(&second_run, RunCommand::Start)
            .await
            .unwrap();
        let compacted_again = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                match second_events.recv().await.unwrap().event {
                    RunEvent::ContextCompacted { .. } => break true,
                    RunEvent::RunCompleted { .. }
                    | RunEvent::RunCancelled { .. }
                    | RunEvent::RunFailed { .. } => break false,
                    _ => {}
                }
            }
        })
        .await
        .unwrap_or(false);
        assert!(
            !compacted_again,
            "a restored window below the active model's 80% threshold must not compact again"
        );
        let _ = manager.cancel_run(&first_run).await;
        let _ = manager.cancel_run(&second_run).await;
        mock.shutdown().await;
    }

    #[tokio::test]
    async fn list_runs_shows_created_run() {
        let brain = Brain::from_config(test_config()).unwrap();
        let manager = RunManager::new(brain);
        let _id = manager.create_run("hello", None, vec![]).await.unwrap();
        let runs = manager.list_runs().await;
        assert_eq!(runs.len(), 1);
    }

    #[tokio::test]
    async fn cancel_run_sends_command() {
        let brain = Brain::from_config(test_config()).unwrap();
        let manager = RunManager::new(brain);
        let run_id = manager
            .create_run("hello", None, vec![])
            .await
            .unwrap()
            .run_id;
        // Cancel before start should work
        manager.cancel_run(&run_id).await.unwrap();
    }

    #[tokio::test]
    async fn steer_interrupts_an_in_flight_model_request_and_continues_same_run() {
        use crate::eval::mock_llm::{MockScript, MockStep, start_mock_server};

        let mock = start_mock_server(MockScript {
            steps: vec![
                MockStep::DelayedText {
                    text: "obsolete answer".into(),
                    delay_ms: 2_000,
                },
                MockStep::Text {
                    text: "steered answer".into(),
                    cache_hit: 0,
                    cache_miss: 0,
                },
            ],
        })
        .await
        .unwrap();
        let brain = Brain::from_config(test_config_with_base_url(&mock.base_url)).unwrap();
        let manager = RunManager::new(brain);
        let run_id = manager
            .create_run("original request", None, vec![])
            .await
            .unwrap()
            .run_id;
        let mut events = manager.subscribe(&run_id).await.unwrap();
        manager.command(&run_id, RunCommand::Start).await.unwrap();

        loop {
            if matches!(
                events.recv().await.unwrap().event,
                RunEvent::TurnStarted { .. }
            ) {
                break;
            }
        }
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while mock.call_count() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("first model request should be in flight");

        manager
            .steer_run(&run_id, "steer-1".into(), "new direction".into())
            .await
            .unwrap();

        let mut saw_queued = false;
        let mut saw_interrupted = false;
        let final_text = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                match events.recv().await.unwrap().event {
                    RunEvent::SteerQueued { steer_id, .. } => {
                        assert_eq!(steer_id, "steer-1");
                        saw_queued = true;
                    }
                    RunEvent::MessageInterrupted { reason, .. } => {
                        assert_eq!(reason, "user_steer");
                        assert!(saw_queued, "acceptance must precede interruption");
                        saw_interrupted = true;
                    }
                    RunEvent::RunCompleted { final_text } => break final_text,
                    RunEvent::RunFailed { error } => panic!("run failed: {error}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("steer should interrupt without waiting for the delayed response");

        assert!(saw_queued);
        assert!(saw_interrupted);
        assert_eq!(final_text, "steered answer");
        mock.shutdown().await;
    }

    #[tokio::test]
    async fn steer_interrupts_an_in_flight_tool_and_pairs_its_terminal_event() {
        use crate::eval::mock_llm::{MockScript, MockStep, MockToolCall, start_mock_server};

        let mock = start_mock_server(MockScript {
            steps: vec![
                MockStep::ToolCalls {
                    tools: vec![MockToolCall {
                        name: "shell".into(),
                        arguments: serde_json::json!({
                            "command": "sleep 2; echo obsolete"
                        }),
                    }],
                    cache_hit: 0,
                    cache_miss: 0,
                },
                MockStep::Text {
                    text: "continued after tool interrupt".into(),
                    cache_hit: 0,
                    cache_miss: 0,
                },
            ],
        })
        .await
        .unwrap();
        let mut config = test_config_with_base_url(&mock.base_url);
        config.permissions.mode = crate::permission::PermissionMode::Yolo;
        let brain = Brain::from_config(config).unwrap();
        let manager = RunManager::new(brain);
        let run_id = manager
            .create_run("run the command", None, vec![])
            .await
            .unwrap()
            .run_id;
        let mut events = manager.subscribe(&run_id).await.unwrap();
        manager.command(&run_id, RunCommand::Start).await.unwrap();

        loop {
            if matches!(
                events.recv().await.unwrap().event,
                RunEvent::ToolStarted { .. }
            ) {
                break;
            }
        }
        manager
            .steer_run(&run_id, "steer-tool".into(), "stop that command".into())
            .await
            .unwrap();

        let mut interrupted_tool = false;
        let final_text = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                match events.recv().await.unwrap().event {
                    RunEvent::ToolEnded {
                        result, is_error, ..
                    } if is_error => {
                        assert!(result.to_ascii_lowercase().contains("interrupt"));
                        interrupted_tool = true;
                    }
                    RunEvent::RunCompleted { final_text } => break final_text,
                    RunEvent::RunFailed { error } => panic!("run failed: {error}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("steer should not wait for the long-running tool");

        assert!(interrupted_tool);
        assert_eq!(final_text, "continued after tool interrupt");
        mock.shutdown().await;
    }

    #[tokio::test]
    async fn steer_preserves_partial_model_text_when_interrupting_a_stream() {
        use crate::eval::mock_llm::{MockScript, MockStep, start_mock_server};

        let mock = start_mock_server(MockScript {
            steps: vec![
                MockStep::StreamingText {
                    first: "useful partial".into(),
                    rest: " obsolete tail".into(),
                    delay_ms: 2_000,
                },
                MockStep::Text {
                    text: "replacement answer".into(),
                    cache_hit: 0,
                    cache_miss: 0,
                },
            ],
        })
        .await
        .unwrap();
        let brain = Brain::from_config(test_config_with_base_url(&mock.base_url)).unwrap();
        let manager = RunManager::new(brain);
        let run_id = manager
            .create_run("original request", None, vec![])
            .await
            .unwrap()
            .run_id;
        let mut events = manager.subscribe(&run_id).await.unwrap();
        manager.command(&run_id, RunCommand::Start).await.unwrap();

        loop {
            if matches!(
                events.recv().await.unwrap().event,
                RunEvent::ModelStreaming { .. }
            ) {
                break;
            }
        }
        manager
            .steer_run(&run_id, "steer-partial".into(), "replace it".into())
            .await
            .unwrap();

        let partial = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if let RunEvent::MessageInterrupted {
                    partial_message, ..
                } = events.recv().await.unwrap().event
                {
                    break partial_message;
                }
            }
        })
        .await
        .expect("stream should be interrupted promptly")
        .expect("visible partial output should be retained");
        assert!(
            partial
                .content
                .as_deref()
                .is_some_and(|text| text.contains("useful partial"))
        );
        assert!(
            !partial
                .content
                .as_deref()
                .unwrap_or_default()
                .contains("obsolete tail")
        );
        mock.shutdown().await;
    }

    #[tokio::test]
    async fn steer_is_rejected_after_terminal_event_even_if_state_mirror_lags() {
        use crate::eval::mock_llm::{MockScript, MockStep, start_mock_server};

        let mock = start_mock_server(MockScript {
            steps: vec![MockStep::Text {
                text: "done".into(),
                cache_hit: 0,
                cache_miss: 0,
            }],
        })
        .await
        .unwrap();
        let brain = Brain::from_config(test_config_with_base_url(&mock.base_url)).unwrap();
        let manager = RunManager::new(brain);
        let run_id = manager
            .create_run("finish", None, vec![])
            .await
            .unwrap()
            .run_id;
        let mut events = manager.subscribe(&run_id).await.unwrap();
        manager.command(&run_id, RunCommand::Start).await.unwrap();
        loop {
            if matches!(
                events.recv().await.unwrap().event,
                RunEvent::RunCompleted { .. }
            ) {
                break;
            }
        }

        manager
            .steer_run(&run_id, "late-steer".into(), "too late".into())
            .await
            .expect_err("terminal runs must reject steers");
        mock.shutdown().await;
    }

    #[tokio::test]
    async fn command_to_nonexistent_fails() {
        let brain = Brain::from_config(test_config()).unwrap();
        let manager = RunManager::new(brain);
        let result = manager.command("nonexistent", RunCommand::Cancel).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn create_run_with_workdir() {
        let brain = Brain::from_config(test_config()).unwrap();
        let manager = RunManager::new(brain);
        let run_id = manager
            .create_run_with_workdir("hello", None, Some("/tmp".to_string()), vec![], None, false)
            .await
            .unwrap()
            .run_id;
        assert!(!run_id.is_empty());
    }

    #[tokio::test]
    async fn multiple_concurrent_runs() {
        let brain = Brain::from_config(test_config()).unwrap();
        let manager = RunManager::new(brain);

        // Create two runs — they should coexist
        let id1 = manager
            .create_run("task 1", None, vec![])
            .await
            .unwrap()
            .run_id;
        let id2 = manager
            .create_run("task 2", None, vec![])
            .await
            .unwrap()
            .run_id;

        let runs = manager.list_runs().await;
        assert_eq!(runs.len(), 2);
        assert!(runs.contains(&id1));
        assert!(runs.contains(&id2));
    }

    #[tokio::test]
    async fn cancel_all_cancels_every_run() {
        let brain = Brain::from_config(test_config()).unwrap();
        let manager = RunManager::new(brain);

        let _id1 = manager.create_run("task 1", None, vec![]).await.unwrap();
        let _id2 = manager.create_run("task 2", None, vec![]).await.unwrap();
        assert_eq!(manager.list_runs().await.len(), 2);

        manager.cancel_all().await;
        // After cancel_all, runs are still tracked (they transition to Cancelled)
        // but they should eventually be done.
    }

    #[tokio::test]
    async fn cancel_runs_for_session_only_cancels_matching_session() {
        let brain = Brain::from_config(test_config()).unwrap();
        let manager = RunManager::new(brain);

        let id1 = manager
            .create_run("task 1", Some("sess-a".into()), vec![])
            .await
            .unwrap();
        let id2 = manager
            .create_run("task 2", Some("sess-b".into()), vec![])
            .await
            .unwrap();

        let mut rx1 = manager.subscribe(&id1.run_id).await.unwrap();
        let cancelled = manager.cancel_runs_for_session("sess-a").await;
        assert_eq!(cancelled, 1);

        // sess-a should transition to Cancelled even before Start is ever sent.
        let mut saw_cancelled = false;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(env)) =
                tokio::time::timeout(std::time::Duration::from_millis(200), rx1.recv()).await
            {
                if matches!(env.event, RunEvent::RunCancelled { .. }) {
                    saw_cancelled = true;
                    break;
                }
            }
        }
        assert!(saw_cancelled, "sess-a run should emit RunCancelled");

        // sess-b must still be untouched in Created state.
        assert_eq!(
            manager.run_state(&id2.run_id).await.unwrap(),
            RunState::Created
        );

        // Clean up remaining run cleanly via shutdown_all.
        manager.shutdown_all().await;
    }

    #[tokio::test]
    async fn reaps_completed_runs_under_repeated_create_run_completions() {
        use crate::eval::mock_llm::{MockScript, MockStep, start_mock_server};

        let mock = start_mock_server(MockScript {
            steps: vec![MockStep::Text {
                text: "done".into(),
                cache_hit: 0,
                cache_miss: 0,
            }],
        })
        .await
        .unwrap();

        let mut cfg = test_config_with_base_url(&mock.base_url);
        cfg.memory = Some(crate::config::MemoryConfig {
            mode: "stateless".into(),
            ..crate::config::MemoryConfig::default()
        });
        let brain = Brain::from_config(cfg).unwrap();
        let manager = RunManager::new(brain);

        let mut completed_ids = Vec::new();
        for i in 0..40 {
            let run_id = manager
                .create_run(&format!("task {i}"), Some("sess-repeat".into()), vec![])
                .await
                .unwrap()
                .run_id;
            let mut events = manager.subscribe(&run_id).await.unwrap();
            manager.command(&run_id, RunCommand::Start).await.unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if matches!(
                        events.recv().await.unwrap().event,
                        RunEvent::RunCompleted { .. }
                    ) {
                        break;
                    }
                }
            })
            .await
            .expect("run should complete");

            // Wait for state mirror task to mark RunHandle terminal + completed_at.
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let runs = manager.runs.lock().await;
                    let h = runs.get(&run_id).unwrap();
                    if h.is_done() && h.completed_at().is_some() {
                        break;
                    }
                    drop(runs);
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("state mirror should record terminal state and completed_at");

            completed_ids.push(run_id);
        }

        // Creating the 41st run must prune the 40 finished runs down to 32 (leaving 33 total).
        let active_id = manager
            .create_run("active", Some("sess-repeat".into()), vec![])
            .await
            .unwrap()
            .run_id;

        let tracked = manager.list_runs().await;
        assert_eq!(tracked.len(), MAX_RETAINED_FINISHED_RUNS + 1);
        assert!(tracked.contains(&active_id));
        // The oldest 8 runs should have been reaped while the newest stay retained.
        for old_id in &completed_ids[..8] {
            assert!(
                !tracked.contains(old_id),
                "oldest finished run {old_id} should have been reaped"
            );
        }
        assert!(tracked.contains(completed_ids.last().unwrap()));

        let _ = manager.cancel_run(&active_id).await;
        mock.shutdown().await;
    }

    #[tokio::test]
    async fn run_loop_guard_warns_at_3_and_breaks_at_6() {
        use crate::eval::mock_llm::{MockScript, MockStep, MockToolCall, start_mock_server};

        let steps = (0..7)
            .map(|_| MockStep::ToolCalls {
                tools: vec![MockToolCall {
                    name: "shell".into(),
                    arguments: serde_json::json!({ "command": "false" }),
                }],
                cache_hit: 0,
                cache_miss: 0,
            })
            .collect();
        let mock = start_mock_server(MockScript { steps }).await.unwrap();

        let mut cfg = test_config_with_base_url(&mock.base_url);
        cfg.permissions.mode = crate::permission::PermissionMode::Yolo;
        cfg.memory = Some(crate::config::MemoryConfig {
            mode: "stateless".into(),
            ..crate::config::MemoryConfig::default()
        });
        let brain = Brain::from_config(cfg).unwrap();
        let manager = RunManager::new(brain);

        let run_id = manager
            .create_run("loop test", None, vec![])
            .await
            .unwrap()
            .run_id;
        let mut events = manager.subscribe(&run_id).await.unwrap();
        manager.command(&run_id, RunCommand::Start).await.unwrap();

        let err = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match events.recv().await.unwrap().event {
                    RunEvent::RunFailed { error } => break error,
                    RunEvent::RunCompleted { final_text } => {
                        panic!("expected RunFailed from LoopGuard, got RunCompleted({final_text})")
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("run should fail via loop guard");

        assert!(err.contains("Loop guard"));
        assert_eq!(mock.call_count(), 6);
        let snapshot = manager.context_snapshot_for_run(&run_id).await.unwrap();
        assert!(
            snapshot.iter().any(|m| {
                m.role == crate::types::Role::System
                    && m.content
                        .as_deref()
                        .is_some_and(|c| c.contains("Loop guard warning"))
            }),
            "expected LoopGuard warning system message in transcript"
        );

        mock.shutdown().await;
    }

    #[tokio::test]
    async fn reap_retains_non_terminal_and_latest_per_session_past_ttl() {
        let brain = Brain::from_config(test_config()).unwrap();
        let manager = RunManager::new(brain);

        let active_id = manager
            .create_run("still running", Some("sess-a".into()), vec![])
            .await
            .unwrap()
            .run_id;
        let old_a1 = manager
            .create_run("a1", Some("sess-a".into()), vec![])
            .await
            .unwrap()
            .run_id;
        let old_a2 = manager
            .create_run("a2", Some("sess-a".into()), vec![])
            .await
            .unwrap()
            .run_id;
        let old_none = manager
            .create_run("no-sess", None, vec![])
            .await
            .unwrap()
            .run_id;

        let now = std::time::Instant::now();
        let ten_mins_ago = now.checked_sub(std::time::Duration::from_secs(600)).unwrap();
        let nine_mins_ago = now.checked_sub(std::time::Duration::from_secs(540)).unwrap();

        let mut runs = manager.runs.lock().await;
        for (id, ts) in [
            (&old_a1, ten_mins_ago),
            (&old_a2, nine_mins_ago),
            (&old_none, ten_mins_ago),
        ] {
            let h = runs.get(id).unwrap();
            *h.state.write() = RunState::Completed;
            *h.completed_at.write() = Some(ts);
        }

        prune_finished_handles(&mut runs, now);

        assert!(runs.contains_key(&active_id), "non-terminal run must stay");
        assert!(
            runs.contains_key(&old_a2),
            "latest finished run for sess-a must stay past TTL"
        );
        assert!(
            !runs.contains_key(&old_a1),
            "superseded finished run for sess-a past TTL must be reaped"
        );
        assert!(
            !runs.contains_key(&old_none),
            "sessionless finished run past TTL must be reaped"
        );
        drop(runs);
        let _ = manager.cancel_run(&active_id).await;
    }

    #[tokio::test]
    async fn terminal_run_persists_usage_populates_hot_cache_and_releases_heavy_snapshots() {
        use crate::eval::mock_llm::{MockScript, MockStep, start_mock_server};

        let mock = start_mock_server(MockScript {
            steps: vec![MockStep::Text {
                text: "all done cleanly".into(),
                cache_hit: 0,
                cache_miss: 0,
            }],
        })
        .await
        .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let storage = crate::memory::storage::Storage::new(
            dir.path().join("memory.db").to_string_lossy().as_ref(),
        )
        .unwrap();
        let sm = Arc::new(SessionManager::new(storage));
        let sid = sm
            .save(
                None,
                &[Message::user("prior q"), Message::assistant("prior a")],
                "/tmp",
                "mock",
            )
            .unwrap();
        let preloaded = sm.resume_messages_arc(&sid).unwrap().unwrap();

        let brain = Brain::from_config(test_config_with_base_url(&mock.base_url)).unwrap();
        let manager = RunManager::new(brain).with_session_manager(sm.clone());

        let created = manager
            .create_run_from(CreateRunRequest {
                intent: UserIntent::parse("follow up"),
                session_id: Some(sid.clone()),
                working_dir: Some("/tmp".into()),
                history: Vec::new(),
                preloaded_history: Some(preloaded),
                initial_goal: None,
                initial_goal_completed: false,
                user_images: Vec::new(),
                existing_prompt_id: None,
                scoped_tool_factory: None,
            })
            .await
            .unwrap();
        let run_id = created.run_id;
        let prompt_id = created.prompt_id.unwrap();
        let mut rx = manager.subscribe(&run_id).await.unwrap();
        manager.command(&run_id, RunCommand::Start).await.unwrap();

        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match rx.recv().await.unwrap().event {
                    RunEvent::RunCompleted { .. } => break,
                    RunEvent::RunFailed { error } => panic!("unexpected failure: {error}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("run should complete");

        // Give writer thread a tiny moment to complete post-broadcast memory release.
        for _ in 0..40 {
            let empty_snap = manager
                .context_snapshot_for_run(&run_id)
                .await
                .is_some_and(|v| v.is_empty());
            if empty_snap {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        // 1. Canonical transcript + prompt status + usage_snapshot durably persisted.
        let resumed = sm.resume(&sid).unwrap().unwrap();
        assert_eq!(resumed.messages.len(), 4);
        assert_eq!(
            resumed
                .prompts
                .iter()
                .find(|p| p.id == prompt_id)
                .map(|p| p.status.as_str()),
            Some("completed")
        );
        assert!(
            sm.load_usage_snapshot(&sid)
                .unwrap()
                .is_some_and(|u| u.used_tokens > 0),
            "usage_snapshot must be persisted to SQLite on terminal completion"
        );
        // Uncompacted run must NOT have written a `session_model_windows` row.
        assert_eq!(sm.model_window_checkpoint_shape(&sid).unwrap(), None);

        // 2. Heavy snapshots released on retained terminal RunHandle; tiny usage_snapshot kept.
        {
            let runs = manager.runs.lock().await;
            let handle = runs.get(&run_id).unwrap();
            assert!(
                handle.context_snapshot().is_empty(),
                "terminal RunHandle should release context_snapshot once persisted"
            );
            assert!(
                handle.model_window_snapshot().is_empty(),
                "terminal RunHandle should release model_window_snapshot once persisted"
            );
            assert!(
                handle.recent_events.read().is_empty(),
                "terminal RunHandle should release recent_events ring once flushed"
            );
            assert!(
                handle.usage_snapshot().used_tokens > 0,
                "tiny usage_snapshot must remain available on handle"
            );
        }

        // 3. HotSessionCache is already warm for the very next turn.
        let next_loaded = sm.resume_messages_arc(&sid).unwrap().unwrap();
        assert_eq!(next_loaded.messages.len(), 4);

        mock.shutdown().await;
    }
}
