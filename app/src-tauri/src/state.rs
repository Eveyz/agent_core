use agent_core::{McpClientManager, RunManager};
use parking_lot::Mutex;
use std::sync::Arc;
use tokio::sync::Mutex as AsyncMutex;

use crate::agent_conversation_runtime;
use crate::preview;

pub(crate) struct AppState {
    /// The RunManager owns the Brain and tracks all active Runs.
    pub(crate) run_manager: Arc<AsyncMutex<RunManager>>,
    /// Lock-free snapshot of the active Brain (kept synced on config/model updates)
    /// so Channel routing and ChannelDriver never call `blocking_lock()` on `run_manager`.
    pub(crate) brain_snapshot: Arc<parking_lot::RwLock<Arc<agent_core::Brain>>>,
    pub(crate) config_path: String,
    pub(crate) project_manager: Arc<Mutex<agent_core::ProjectManager>>,
    pub(crate) session_manager: Arc<agent_core::SessionManager>,
    pub(crate) storage: agent_core::memory::storage::Storage,
    /// PLAN-0009: custom agent registry (CRUD over the `agents` table).
    pub(crate) agent_registry: agent_core::agent_registry::AgentRegistry,
    /// Durable local inboxes and task state for agent-to-agent messages.
    pub(crate) agent_messaging: agent_core::AgentMessaging,
    /// Durable goal and lifecycle state for autonomous agent coordination.
    pub(crate) swarm_coordinator: agent_core::SwarmCoordinator,
    /// Background consumer for durable agent inbox tasks.
    #[allow(dead_code)]
    pub(crate) agent_dispatcher: Arc<agent_core::AgentInboxDispatcher>,
    /// Serializes saved-agent turns and protects user turns from peer preemption.
    pub(crate) active_agent_runs: agent_core::ActiveAgentRuns,
    /// Channel seam: command/observe/snapshot/list.
    pub(crate) channel_room: agent_core::ChannelRoom,
    /// Zero-polling async per-workspace lease manager for Channel runs.
    pub(crate) channel_workspace_leases: agent_core::WorkspaceLeaseManager,
    /// Routes tool approvals to the saved-agent contact turn that requested them.
    pub(crate) agent_conversation_runtime: agent_conversation_runtime::AgentConversationRuntime,
    /// Durable orchestration kernel shared by mentions and saved workflows.
    pub(crate) workflow_runtime: Arc<
        agent_core::workflow::runtime::DurableWorkflowRuntime<
            agent_core::workflow::runtime::SqliteWorkflowStore,
        >,
    >,
    /// Durable draft/compiler/catalog service used by `/workflow` Runs.
    pub(crate) workflow_authoring: Arc<agent_core::workflow::runtime::WorkflowAuthoringService>,
    /// Interactive tool-approval broker for desktop workflow Studio test runs.
    pub(crate) workflow_approval_resolver: agent_core::runtime::ApprovalResolver,
    /// Rollback switch for run-scoped `@CustomAgent` planning.
    pub(crate) agent_mentions_enabled: bool,
    /// MCP client manager — connects to configured MCP servers.
    pub(crate) mcp_manager: Arc<AsyncMutex<McpClientManager>>,
    /// Snapshot of discovered MCP tool definitions, updated after every
    /// connect/reconnect.  Read synchronously by the per-Run registration
    /// callback so `build_tool_registry` never races with `connect_all`.
    pub(crate) mcp_tool_defs: Arc<parking_lot::RwLock<Vec<agent_core::McpToolDef>>>,
    /// Localhost preview subsystem (static + framework dev servers).
    pub(crate) preview_manager: Arc<preview::PreviewManager>,
    /// Event-driven Min-Heap scheduled task engine.
    pub(crate) cron_engine: Arc<agent_core::CronEngine>,
}
