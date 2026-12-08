//! Durable workflow runtime.
//!
//! This module is intentionally separate from the legacy canvas executor. It
//! owns durable orchestration while the existing agent runtime continues to own
//! a single agent's model/tool loop.

mod activity;
mod authoring;
mod authoring_tool;
mod custom_agent;
mod engine;
mod legacy;
mod mention;
mod model;
mod reducer;
mod store;
mod tool;
mod workflow_mention;

pub use activity::{
    ActivityAdapter, ActivityDescriptor, ActivityInvocation, ActivityOutcome, ActivityRegistry,
    RecoveryDisposition,
};
pub use authoring::{
    AgentBinding, ApplyWorkflowDraft, DraftStep, DraftStepKind, InlineAgentBlueprint,
    PublishWorkflowDraft, PublishedWorkflowReceipt, SaveWorkflowDraft, WorkflowAuthoringService,
    WorkflowDraftReceipt, WorkflowDraftRecord, WorkflowDraftSpec, WorkflowLibraryEntry,
    WorkflowLifecycle, WorkflowRuntimeRunSummary, WorkflowScope, WorkflowSourceKind,
};
pub use authoring_tool::{
    WorkflowApplyDraftTool, WorkflowCatalogTool, WorkflowPreviewTool, WorkflowPublishTool,
    WorkflowSaveDraftTool, workflow_authoring_tool_factory,
};
pub use custom_agent::{
    AgentHandoff, CUSTOM_AGENT_ACTIVITY_KIND, CustomAgentActivityAdapter, FrozenCustomAgentConfig,
    WorkflowNodeStreamEvent, WorkflowStreamListener,
};
pub use engine::{DurableWorkflowRuntime, WorkflowRuntime, WorkflowStateListener};
pub use legacy::LegacyWorkflowCompiler;
pub use mention::{
    AgentMention, MentionManifest, MentionPlan, MentionTask, MentionWorkflowCompiler,
    derive_mention_request_id,
};
pub use model::*;
pub use store::{InMemoryWorkflowStore, SqliteWorkflowStore, WorkflowStore};
pub use tool::MentionWorkflowTool;
pub use workflow_mention::{
    WorkflowMention, WorkflowMentionCompiler, WorkflowMentionManifest, WorkflowMentionPlan,
    WorkflowMentionTask, WorkflowMentionTool, workflow_mention_tool_factory,
};
