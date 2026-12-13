pub mod agent_messaging;
pub mod agent_registry;
pub mod agent_swarm;
pub mod attachments;
pub mod background;
pub mod channel;
pub mod client;
pub mod compressor;
pub mod config;
pub mod context;
pub mod context_processor;
pub mod cron;
pub mod error_recovery;
pub mod eval;
pub mod hooks;
pub mod hygiene;
pub mod mcp;
pub mod memory;
pub mod mode;
pub mod model_capabilities;
pub mod model_discovery;
pub mod paths;
pub mod permission;
pub mod project;
pub mod prompt;
pub mod provider_catalog;
pub mod reflector;
pub mod runtime;
pub mod session;
pub mod skills;
pub mod subagent;
pub mod tasks;
pub mod todo;
pub mod tools;
pub mod trace;
pub mod types;
pub mod util;
pub mod workflow;
pub mod workspace_isolation;

#[cfg(test)]
mod perf_benchmarks;

pub use agent_messaging::dispatcher::{AgentInboxDispatcher, AgentMessageExecutor};
pub use agent_messaging::{
    AGENT_MESSAGE_SCHEMA_V1, ActiveAgentRunLease, ActiveAgentRuns, AgentConversation, AgentMessage,
    AgentMessageEvent, AgentMessageTask, AgentMessaging, AgentRunLane, AgentTaskCommand,
    AgentTaskStatus, ClaimedAgentMessage, DeliveryReceipt, MAX_AGENT_MESSAGE_HOPS, MessageKind,
    MessageObservation, MessagePart, PeerMessageRoute, SendAgentMessage,
};
pub use agent_swarm::{
    CompleteSwarmTool, ExecutionScope, FinalizeOutcome, FinalizeReport, SendAgentMessageTool,
    StartSwarm, SwarmCommand, SwarmCoordinator, SwarmEvent, SwarmObservation, SwarmRun,
    SwarmSnapshot, SwarmStatus, SwarmToolContext, TurnAccess, TurnWorkspaceLease,
    register_swarm_tools,
};
pub use channel::{
    AgentTurnAssignment, AgentTurnContext, AgentTurnLedger, AgentTurnStatus, CHANNEL_RUN_MAX_HOPS,
    CHANNEL_RUN_MAX_MESSAGES, CHANNEL_RUN_MAX_TURNS, COLLABORATION_CONTRACT, Channel,
    ChannelArtifact, ChannelCommand, ChannelDriver, ChannelEntry, ChannelEntryType,
    ChannelEventSink, ChannelListItem, ChannelListPage, ChannelMembership, ChannelRoom, ChannelRun,
    ChannelRunMode, ChannelRunStatus, ChannelStore, ChannelToolContext, ChannelTurnSignals,
    ChannelWorkspaceMode, ClassifiedIntent, CommandOutcome, CreateChannel, DISCUSSION_MAX_ROUNDS,
    FakeExecutor, HandoffRequest, IntentClassifier, ListScope, LiveTurn, MembershipRole,
    ModelIntentClassifier, NoopChannelEventSink, ObserveCursor, PendingAction, PriorSpeaker,
    ProjectedTurnInput, QueuedRunView, ROOM_TALK_CONTRACT, ReadState, RoomBoard, RoomExecutor,
    RoomSnapshot, RunView, SpeakerOutput, SpeakerPlan, TurnOutcome, WorkspaceAccess,
    WorkspaceLease, WorkspaceLeaseManager, access_for_agent, causal_entries, coordinate,
    coordinate_with, coordinate_with_history, coordinator_model_key, dynamic_round_brief,
    group_room_orchestration, group_room_orchestration_with_prior, is_silent_reply,
    mentioned_member_ids, order_round_speakers, parse_classified_intent, parse_turn_outcome,
    project, project_enriched, register_channel_tools, resolve_responders, resolve_run_mode,
    resolved_title, sequential_review_orchestration, speaker_assignment, speaker_plan,
    speaker_plan_classified, speaker_plan_classified_with_history, speaker_plan_with,
    static_channel_orchestration, strip_outcome_from_messages, text_addresses_all,
    user_facing_run_error, visible_turn_text,
};
pub use config::{
    ApiMode, Config, MemoryConfig, MemoryMode, ModelConfig, ReflectionConfig, RuntimeOverrides,
    default_config_path, default_scaffold_config, load_or_init_default, resolve_env_value,
};
pub use context::{
    CacheHint, Context, ContextEngine, ContextSegment, ContextSegmentUsage, ContextUsageSnapshot,
    RefreshPolicy, Stability,
};
pub use context_processor::{ContextProcessor, TransformContextFn};
pub use memory::{
    LifecycleReport, MemoryCategory, MemoryManager, MemoryStats, RecallIntent, SalienceConfig,
    SalienceScorer, ScoredRecord,
};
pub use mode::AgentMode;
pub use model_capabilities::{
    DEFAULT_CONTEXT_TOKENS, ModelCapabilities, format_context_label, lookup_capabilities,
    resolve_context_tokens, resolve_max_output_tokens, resolve_supports_images,
};
pub use model_discovery::{
    CapabilitySource, ConnectionTestResponse, DiscoverModelsRequest, DiscoverModelsResponse,
    DiscoveredModel, discover_provider_models, resolve_effective_capabilities,
    test_provider_connection,
};
pub use provider_catalog::{
    AuthKind, DiscoveryMode, ProviderCategory, ProviderPresetInfo, RecommendedModel,
    RegionalEndpoint, ThinkingWireStyle, all_provider_presets, match_preset, preset_by_id,
    resolve_thinking_wire,
};
pub use tokio_util::sync::CancellationToken;
pub use tools::{Tool, ToolRegistry, ToolUpdateFn, build_tool_by_name};
pub use types::{
    AgentState, EventReceiver, EventSender, FunctionCall, FunctionSchema, ImageAttachment, Message,
    MessageDelta, ReasoningState, Role, StreamEvent, ToolCall, ToolDefinition, ToolExecutionMode,
    ToolResultRecord,
};

// New harness modules
pub use attachments::{
    MAX_ATTACHMENT_BYTES, attachment_url, resolve_attachment_ref, reuse_session_image,
    save_session_image,
};
pub use compressor::{
    CompressionResult, Compressor, RollingSummary, SummarizeRequest, SummaryFiles, TurnSummary,
    merge_summary,
};
pub use cron::{
    CompiledCron, CreateCronJobInput, CronDashboardSnapshot, CronDashboardStats, CronEngine,
    CronEvent, CronEventCallback, CronExecutionOutcome, CronJob, CronJobRun, CronJobView,
    CronPermissionProfile, CronScheduler, CronTargetType, CronTaskExecutor, CronTimezone,
    CronjobStore, MisfirePolicy, SchedulePreview, ScheduleSpec, cron_session_id, preview_schedule,
};
pub use error_recovery::{RecoveryAction, RecoveryContext, RecoveryEngine};
pub use eval::{
    CollectOpts, EvalMode, EvalRunOptions, HARNESS_FAIL_TAGS, HarnessConfig, ModelInfo, RunLedger,
    SuiteSummary, collect_ledger, load_trace_jsonl, matrix_from_summaries, render_report_md,
    resolve_suite_dir, run_suite, summarize_suite, write_matrix, write_report,
};
pub use hooks::{Hook, HookAction, HookEvent, HookRegistry};
pub use mcp::{
    McpChannel, McpClientManager, McpConfig, McpServerConfig, McpTool, McpToolDef, McpTransport,
};
pub use permission::{
    ApprovalChoice, ApprovalLevel, ApprovalPrompt, ApprovalScope, AuditEntry, AuditLog, AuditStats,
    CommandAnalysis, ConfigRule, DangerLevel, LivePermissionStore, OsSandboxMode, OsSandboxSpec,
    PermissionConfig, PermissionDecision, PermissionGovernanceSnapshot, PermissionMode,
    PermissionPolicy, PermissionRule, RuleSource, ToolPermissionPattern, WhitelistEntry,
    WhitelistManager, analyze_shell_command, is_destructive_command, is_readonly_command,
    os_sandbox_available, os_sandbox_backend_name,
};
pub use project::{
    Project, ProjectManager, SidebarSessionMeta, default_project_path, documents_dir,
    sanitize_project_folder_name,
};
pub use reflector::{Digester, Reflector, Suggestion, SuggestionAction, SuggestionKind};
pub use runtime::{
    ApprovalResolver, Brain, CacheStatus, ChildId, ClarificationAnswers, ClarificationOption,
    ClarificationQuestion, ClarificationRequest, CreateRunRequest, CreateRunResult, Envelope,
    EventGuard, EventLog, ExecutionPhase, ExecutionState, ExtraToolContext, FileLedger,
    InputResolver, ManualCompactOutcome, ProcessSupervisor, Run, RunCommand, RunEvent, RunHandle,
    RunId, RunManager, RunState, STEER_MID_RUN_PREFIX, SteerEntry, SupervisedChild, UserIntent,
    compact_context_now, parse_user_intent,
};
pub use rusqlite;
pub use session::{
    LoadedSessionTranscript, Prompt, PromptHeader, Session, SessionArtifact, SessionCounts,
    SessionManager, SessionMeta, SessionPage, SubagentResultLike, classify_artifact_kind,
    is_trackable_session_artifact,
};
pub use workspace_isolation::{
    ApplyBackReport, IsolatedWorkspaceProvision, IsolationKind, SessionWorkspaceMode,
    WorkspaceChange, WorkspaceDiffEntry, WorkspaceDiffStatus,
};
pub use skills::{SkillDiagnostic, SkillLoader, SkillManager, SkillManifest, parse_skill_mentions};
pub use subagent::{Subagent, SubagentConfig, SubagentManager, SubagentResult};
pub use tasks::{TaskBoard, TaskRecord, TaskStatus};
pub use todo::{
    ContinueResolution, ParkedPlanSummary, Plan, PlanDetail, PlanStatus, PlansSnapshot,
    ResumeTarget, SessionPlanStore, SessionTodoStore, TodoItem, TodoList, TodoStatus,
    is_bare_continue, is_continue_cue, is_explicit_plan_resume, is_object_bearing_continue,
    parse_resume_target,
};
pub use trace::TraceCollector;
