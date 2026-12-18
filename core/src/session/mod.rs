//! Session Manager — persist and restore conversation sessions.
//!
//! Sessions are full conversation snapshots saved to SQLite.
//! Unlike Memory (which extracts knowledge), Sessions preserve the raw
//! message history so users can `/resume` exactly where they left off.
//!
//! ```text
//! Session = "what I was doing" (full message history, resumable)
//! Memory  = "what I know"     (extracted facts, searchable, cross-session)
//! ```

mod artifacts;
mod cache;
mod manager;
mod manager_admin;
mod manager_query;
mod manager_save;
mod rows;
mod snapshot;
mod types;

pub use artifacts::SubagentResultLike;
pub use manager::{SessionManager, SubagentLineage};
pub use rows::{META_SELECT, row_to_meta};
pub(crate) use snapshot::{IncrementalTranscriptHasher, write_snapshot_arc_messages};
#[cfg(test)]
pub(crate) use snapshot::{SnapshotMessagesRef, write_snapshot_messages};
pub use types::{
    LoadedSessionTranscript, Prompt, PromptHeader, Session, SessionArtifact, SessionCounts,
    SessionMeta, SessionPage, classify_artifact_kind, is_trackable_session_artifact,
};

#[cfg(test)]
use snapshot::*;

#[cfg(test)]
mod tests;
