//! Agent Runtime Management System.
//!
//! Provides independent, isolated execution spaces ("Runs") for agent requests,
//! with full lifecycle management, process supervision, and clean teardown.
//!
//! ## Architecture
//!
//! ```text
//! RunManager (owns Brain, tracks Runs)
//!   ├── create_run() → RunId
//!   ├── command(run_id, cmd)
//!   └── subscribe(run_id) → event stream
//!
//! Brain (reusable, shared across Runs)
//!   ├── client factory
//!   ├── tool factory
//!   └── memory / skills (shared)
//!
//! Run (per-request, independent)
//!   ├── state machine (Created → Running → Completed/Cancelled/Failed)
//!   ├── ProcessSupervisor (kills all child processes on cancel/drop)
//!   ├── JoinSet (aborts all background tasks on cancel/drop)
//!   └── event log (append-only)
//! ```
//!
//! ## Cleanup guarantee
//!
//! Three layers ensure no leaks:
//! 1. Normal completion → explicit terminal transition
//! 2. Cancel → `cancel_and_cleanup()` kills processes + aborts tasks
//! 3. Drop (RAII) → supervisor + join_set + cancel all fire automatically

pub mod agent_loop;
pub mod approval;
pub mod brain;
pub mod command;
pub mod event;
pub mod event_log;
pub mod execution;
pub mod file_ledger;
pub mod guard;
pub mod input;
pub mod intent;
pub mod manager;
pub mod platform_shell;
pub mod run;
pub mod state;
pub mod steering;
pub mod supervisor;
pub mod tool_orchestrator;
pub mod tool_scheduler;

pub use agent_loop::{CollectedStream, CompactMode, LoopPolicy, StreamPartial};
pub use approval::ApprovalResolver;
pub use brain::{Brain, ExtraToolContext};
pub use command::{RunCommand, STEER_MID_RUN_PREFIX, SteerEntry};
pub use event::{CacheMetrics, CacheStatus, ChildId, Envelope, RunEvent, RunEventEmit, RunId};
pub use event_log::EventLog;
pub use execution::{ExecutionPhase, ExecutionState};
pub use file_ledger::FileLedger;
pub use guard::{EventGuard, LoopAction, LoopGuard};
pub use input::{
    ClarificationAnswers, ClarificationOption, ClarificationQuestion, ClarificationRequest,
    InputResolver,
};
pub use intent::{UserIntent, parse_user_intent};
pub use manager::{CreateRunRequest, CreateRunResult, RunHandle, RunManager};
pub use platform_shell::{is_shell_tool, shell_command, shell_label, shell_program};
pub use run::{ManualCompactOutcome, Run, compact_context_now};
pub use state::RunState;
pub use steering::SteeringController;
pub use supervisor::{ProcessSupervisor, SupervisedChild};
