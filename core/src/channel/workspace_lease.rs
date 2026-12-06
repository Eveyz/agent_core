//! Async per-workspace lease manager for Channel runs.
//!
//! Replaces the legacy Swarm workspace occupation + 400ms polling loop with
//! per-canonical-path `tokio::sync::RwLock` leases:
//! - Multiple read-only agents run in **true parallel** (`WorkspaceAccess::Read`).
//! - Any mutating agent gets **exclusive write access** (`WorkspaceAccess::Write`).
//! - Waiters are woken **immediately** on drop (zero busy-wait polling) and honor
//!   `CancellationToken` cleanly.

use anyhow::{Result, bail};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};
use tokio_util::sync::CancellationToken;

use crate::agent_registry::AgentDef;

/// Tools guaranteed not to mutate workspace files or run arbitrary shell commands.
const READ_ONLY_TOOLS: &[&str] = &[
    "read_file",
    "grep",
    "glob",
    "webfetch",
    "tavily_search",
    "recall_memory",
    "archival_memory_search",
    "conversation_search",
    "todo_read",
    // Native Channel coordination tools only touch SQLite room state, never workspace files.
    "handoff_to",
    "pass_turn",
    "update_room_board",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceAccess {
    Read,
    Write,
}

impl WorkspaceAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "ro",
            Self::Write => "rw",
        }
    }
}

/// Determine whether an agent can safely share a workspace in read-parallel mode.
///
/// Conservative by design: agents with empty tool lists (inherit-all), attached
/// skills (which may register executable scripts), or any non-readonly tool
/// require exclusive `Write` access.
pub fn access_for_agent(agent: &AgentDef) -> WorkspaceAccess {
    if agent.tools.is_empty() || !agent.skills.is_empty() {
        return WorkspaceAccess::Write;
    }
    if agent
        .tools
        .iter()
        .all(|tool| READ_ONLY_TOOLS.contains(&tool.as_str()))
    {
        WorkspaceAccess::Read
    } else {
        WorkspaceAccess::Write
    }
}

enum LeaseGuard {
    Read(#[allow(dead_code)] OwnedRwLockReadGuard<()>),
    Write(#[allow(dead_code)] OwnedRwLockWriteGuard<()>),
}

/// Active workspace lease held for the lifetime of one Channel speaker turn.
/// Dropping the lease immediately wakes any waiting turns and prunes idle path locks.
pub struct WorkspaceLease {
    cwd: PathBuf,
    access: WorkspaceAccess,
    guard: Option<LeaseGuard>,
    locks: Arc<Mutex<HashMap<PathBuf, Arc<RwLock<()>>>>>,
}

impl Drop for WorkspaceLease {
    fn drop(&mut self) {
        // Drop the RwLock guard first so the strong count on the Arc reflects
        // only active waiters + the map entry itself.
        self.guard.take();
        let mut locks = self.locks.lock();
        if let Some(entry) = locks.get(&self.cwd) {
            if Arc::strong_count(entry) == 1 {
                locks.remove(&self.cwd);
            }
        }
    }
}

impl WorkspaceLease {
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn access(&self) -> WorkspaceAccess {
        self.access
    }
}

#[derive(Clone, Default)]
pub struct WorkspaceLeaseManager {
    locks: Arc<Mutex<HashMap<PathBuf, Arc<RwLock<()>>>>>,
}

impl WorkspaceLeaseManager {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock_for(&self, canonical: &Path) -> Arc<RwLock<()>> {
        let mut locks = self.locks.lock();
        locks
            .entry(canonical.to_path_buf())
            .or_insert_with(|| Arc::new(RwLock::new(())))
            .clone()
    }

    /// Acquire a read or write lease on `workspace_dir`, creating the directory
    /// if missing. Returns immediately when uncontended; otherwise awaits asynchronously
    /// until released or `cancel_token` fires.
    pub async fn acquire(
        &self,
        workspace_dir: &Path,
        access: WorkspaceAccess,
        cancel_token: &CancellationToken,
    ) -> Result<WorkspaceLease> {
        if cancel_token.is_cancelled() {
            bail!("channel turn cancelled while waiting for workspace");
        }
        if !workspace_dir.exists() {
            std::fs::create_dir_all(workspace_dir)?;
        }
        let canonical =
            std::fs::canonicalize(workspace_dir).unwrap_or_else(|_| workspace_dir.to_path_buf());
        let lock = self.lock_for(&canonical);

        let guard = match access {
            WorkspaceAccess::Read => {
                tokio::select! {
                    biased;
                    _ = cancel_token.cancelled() => {
                        bail!("channel turn cancelled while waiting for workspace");
                    }
                    g = lock.read_owned() => LeaseGuard::Read(g),
                }
            }
            WorkspaceAccess::Write => {
                tokio::select! {
                    biased;
                    _ = cancel_token.cancelled() => {
                        bail!("channel turn cancelled while waiting for workspace");
                    }
                    g = lock.write_owned() => LeaseGuard::Write(g),
                }
            }
        };

        Ok(WorkspaceLease {
            cwd: canonical,
            access,
            guard: Some(guard),
            locks: self.locks.clone(),
        })
    }

    /// Number of workspace path lock entries currently tracked in RAM.
    pub fn active_lock_count(&self) -> usize {
        self.locks.lock().len()
    }

    /// Try to acquire without waiting. Useful for detecting contention so UI
    /// can reflect `WaitingWorkspace` before awaiting.
    pub fn is_contended(&self, workspace_dir: &Path, access: WorkspaceAccess) -> bool {
        let canonical =
            std::fs::canonicalize(workspace_dir).unwrap_or_else(|_| workspace_dir.to_path_buf());
        let Some(lock) = self.locks.lock().get(&canonical).cloned() else {
            return false;
        };
        match access {
            WorkspaceAccess::Read => lock.try_read().is_err(),
            WorkspaceAccess::Write => lock.try_write().is_err(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_leases_run_concurrently_and_block_writer_until_dropped() {
        let dir = tempfile::TempDir::new().unwrap();
        let manager = WorkspaceLeaseManager::new();
        let cancel = CancellationToken::new();

        let r1 = manager
            .acquire(dir.path(), WorkspaceAccess::Read, &cancel)
            .await
            .unwrap();
        let r2 = manager
            .acquire(dir.path(), WorkspaceAccess::Read, &cancel)
            .await
            .unwrap();
        assert!(manager.is_contended(dir.path(), WorkspaceAccess::Write));
        assert!(!manager.is_contended(dir.path(), WorkspaceAccess::Read));

        let m_clone = manager.clone();
        let path = dir.path().to_path_buf();
        let cancel_clone = cancel.clone();
        let writer = tokio::spawn(async move {
            m_clone
                .acquire(&path, WorkspaceAccess::Write, &cancel_clone)
                .await
        });
        tokio::task::yield_now().await;
        assert!(!writer.is_finished());

        drop(r1);
        drop(r2);
        let write_lease = writer.await.unwrap().unwrap();
        assert_eq!(write_lease.access(), WorkspaceAccess::Write);
    }

    #[tokio::test]
    async fn waiting_lease_cancels_immediately() {
        let dir = tempfile::TempDir::new().unwrap();
        let manager = WorkspaceLeaseManager::new();
        let hold_cancel = CancellationToken::new();
        let _writer = manager
            .acquire(dir.path(), WorkspaceAccess::Write, &hold_cancel)
            .await
            .unwrap();

        let waiter_cancel = CancellationToken::new();
        let c = waiter_cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            c.cancel();
        });
        let result = manager
            .acquire(dir.path(), WorkspaceAccess::Read, &waiter_cancel)
            .await;
        assert!(result.is_err());
    }

    #[test]
    fn access_classification_respects_tools_and_skills() {
        let mut reader = AgentDef {
            id: "reviewer".into(),
            name: "Reviewer".into(),
            tools: vec!["read_file".into(), "grep".into(), "glob".into()],
            ..Default::default()
        };
        assert_eq!(access_for_agent(&reader), WorkspaceAccess::Read);

        reader.skills = vec!["audit".into()];
        assert_eq!(access_for_agent(&reader), WorkspaceAccess::Write);

        let writer = AgentDef {
            id: "coder".into(),
            name: "Coder".into(),
            tools: vec!["read_file".into(), "edit".into()],
            ..Default::default()
        };
        assert_eq!(access_for_agent(&writer), WorkspaceAccess::Write);

        let inherit_all = AgentDef {
            id: "general".into(),
            name: "General".into(),
            tools: Vec::new(),
            ..Default::default()
        };
        assert_eq!(access_for_agent(&inherit_all), WorkspaceAccess::Write);
    }

    #[tokio::test]
    async fn idle_locks_are_evicted_on_drop() {
        let dir = tempfile::TempDir::new().unwrap();
        let manager = WorkspaceLeaseManager::new();
        let cancel = CancellationToken::new();
        {
            let _lease = manager
                .acquire(dir.path(), WorkspaceAccess::Write, &cancel)
                .await
                .unwrap();
            assert_eq!(manager.active_lock_count(), 1);
        }
        assert_eq!(
            manager.active_lock_count(),
            0,
            "idle workspace lock entry should be evicted once no leases hold it"
        );
    }
}
