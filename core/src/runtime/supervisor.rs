//! ProcessSupervisor — owns all child processes spawned by a Run.
//!
//! ## Why this exists
//!
//! `kill_on_drop(true)` is a false safety net:
//! - `tokio::select!` cancellation may delay when the `Child` is actually dropped.
//! - Even when dropped, only the *direct* child is killed — grandchildren
//!   spawned via `sh -c "a | b"` become orphans.
//!
//! ProcessSupervisor fixes both by:
//! 1. Placing each child in its own **process group** (Unix: `setpgid(0, 0)`).
//! 2. Killing the entire group with `killpg(pgid, SIGKILL)`.
//! 3. Calling `wait()` to reap zombies.
//! 4. RAII: `Drop` kills everything, so a Run being dropped never leaks.
//!
//! ## Usage
//!
//! A Run owns its own `ProcessSupervisor`. When the Run is cancelled or
//! dropped, `kill_all()` runs automatically.

use crate::permission::{LivePermissionStore, OsSandboxSpec};
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::{Mutex as AsyncMutex, watch};
use uuid::Uuid;

/// Async waiter for a [`SupervisedChild`] that does not require holding
/// `ProcessSupervisor`'s `parking_lot::Mutex` across `.await`.
#[derive(Clone, Debug)]
pub struct SupervisedChildWaiter {
    child: Arc<AsyncMutex<Option<Child>>>,
    exit_tx: watch::Sender<Option<i32>>,
    exit_rx: watch::Receiver<Option<i32>>,
}

impl SupervisedChildWaiter {
    /// Wait asynchronously for the child process to exit and return its exit code.
    /// Returns `-1` if the process was terminated by a signal or already taken.
    pub async fn wait_exit(&mut self) -> i32 {
        if let Some(code) = *self.exit_rx.borrow() {
            return code;
        }
        let mut guard = self.child.lock().await;
        if let Some(code) = *self.exit_rx.borrow() {
            return code;
        }
        let code = if let Some(ref mut child) = *guard {
            match child.wait().await {
                Ok(status) => status.code().unwrap_or(-1),
                Err(_) => -1,
            }
        } else {
            -1
        };
        *guard = None;
        let _ = self.exit_tx.send(Some(code));
        code
    }
}

/// Handle to a spawned child process, tracked by the supervisor.
#[derive(Debug)]
pub struct SupervisedChild {
    /// The tokio child handle, shared with [`SupervisedChildWaiter`] so callers
    /// can await exit without holding the supervisor's `parking_lot::Mutex`.
    child: Arc<AsyncMutex<Option<Child>>>,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    pid: Option<u32>,
    /// Process group ID. On Unix this equals the child PID (because we use
    /// `process_group(0)`). `None` on non-Unix or if we failed to get the PID.
    pgid: Option<i32>,
    exit_tx: watch::Sender<Option<i32>>,
    exit_rx: watch::Receiver<Option<i32>>,
    /// Human-readable label for debugging / events (e.g. `"shell: cargo build"`).
    pub label: String,
    /// When the process was spawned.
    pub spawned_at: std::time::Instant,
}

impl SupervisedChild {
    fn from_child(mut child: Child, pgid: Option<i32>, label: String) -> Self {
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let pid = child.id();
        let (exit_tx, exit_rx) = watch::channel(None);
        Self {
            child: Arc::new(AsyncMutex::new(Some(child))),
            stdin,
            stdout,
            stderr,
            pid,
            pgid,
            exit_tx,
            exit_rx,
            label,
            spawned_at: std::time::Instant::now(),
        }
    }

    /// Create a cloneable async exit waiter for this child.
    pub fn waiter(&self) -> SupervisedChildWaiter {
        SupervisedChildWaiter {
            child: self.child.clone(),
            exit_tx: self.exit_tx.clone(),
            exit_rx: self.exit_rx.clone(),
        }
    }

    /// The OS process ID, if the child is still alive.
    pub fn pid(&self) -> Option<u32> {
        if self.exit_rx.borrow().is_some() {
            None
        } else {
            self.pid
        }
    }

    /// Take the stdin handle (for writing to the process).
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.stdin.take()
    }

    /// Take the stdout handle (for reading output).
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.stdout.take()
    }

    /// Take the stderr handle.
    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.stderr.take()
    }

    /// Check if the process has exited (non-blocking).
    pub fn try_is_exited(&mut self) -> bool {
        self.try_exit_code().is_some()
    }

    /// Try to get the exit code if the process has exited (non-blocking).
    /// Returns `Some(code)` if exited, `None` if still running.
    /// This calls `try_wait` internally, which reaps the zombie.
    pub fn try_exit_code(&mut self) -> Option<i32> {
        if let Some(code) = *self.exit_rx.borrow() {
            return Some(code);
        }
        let Ok(mut guard) = self.child.try_lock() else {
            return None;
        };
        if let Some(ref mut child) = *guard {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let code = status.code().unwrap_or(-1);
                    *guard = None;
                    let _ = self.exit_tx.send(Some(code));
                    Some(code)
                }
                Ok(None) => None,
                Err(_) => {
                    *guard = None;
                    let _ = self.exit_tx.send(Some(-1));
                    Some(-1)
                }
            }
        } else {
            let _ = self.exit_tx.send(Some(-1));
            Some(-1)
        }
    }

    /// Wait for the process to exit and return its exit status.
    pub async fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
        let mut guard = self.child.lock().await;
        if let Some(ref mut child) = *guard {
            let res = child.wait().await;
            if let Ok(ref status) = res {
                let code = status.code().unwrap_or(-1);
                *guard = None;
                let _ = self.exit_tx.send(Some(code));
            }
            res
        } else {
            Err(io::Error::new(io::ErrorKind::Other, "child already taken"))
        }
    }
}

/// RAII guard that kills a supervised child process group if the owning tool
/// future is cancelled/dropped before explicit cleanup. Call [`Self::disarm`]
/// once the child has been cleaned up on the normal exit path.
pub struct SupervisedChildGuard {
    supervisor: Arc<parking_lot::Mutex<ProcessSupervisor>>,
    child_id: Option<String>,
}

impl SupervisedChildGuard {
    pub fn new(supervisor: Arc<parking_lot::Mutex<ProcessSupervisor>>, child_id: String) -> Self {
        Self {
            supervisor,
            child_id: Some(child_id),
        }
    }

    pub fn disarm(&mut self) {
        self.child_id = None;
    }
}

impl Drop for SupervisedChildGuard {
    fn drop(&mut self) {
        if let Some(child_id) = self.child_id.take() {
            let mut sup = self.supervisor.lock();
            if let Err(e) = sup.kill(&child_id) {
                tracing::warn!(child_id = %child_id, error = %e, "drop guard failed to kill supervised child");
            }
        }
    }
}

/// Manages all child processes for a single Run or Subagent.
///
/// Supports hierarchical child supervisors (e.g. Run → Subagent → Grand-Subagent):
/// - Exiting a subagent kills and reaps ONLY that subagent's own processes
///   without disturbing the parent Run or sibling subagents.
/// - Cancelling or dropping the parent cascades `kill_all()` to every active
///   descendant supervisor automatically (via `Weak` links, so dead children
///   never leak memory).
pub struct ProcessSupervisor {
    children: HashMap<String, SupervisedChild>,
    child_supervisors: Vec<Weak<parking_lot::Mutex<ProcessSupervisor>>>,
    /// Fixed OS sandbox specification (used when no live store is attached).
    sandbox: Arc<OsSandboxSpec>,
    /// Live permission store for real-time OS sandbox hot-reload.
    live_permissions: Option<Arc<LivePermissionStore>>,
}

impl ProcessSupervisor {
    pub fn new() -> Self {
        Self {
            children: HashMap::new(),
            child_supervisors: Vec::new(),
            sandbox: Arc::new(OsSandboxSpec::disabled()),
            live_permissions: None,
        }
    }

    /// Construct a supervisor that enforces an explicit OS sandbox spec on all
    /// spawned child processes (and cascades it to child supervisors).
    pub fn with_sandbox(sandbox: OsSandboxSpec) -> Self {
        Self {
            children: HashMap::new(),
            child_supervisors: Vec::new(),
            sandbox: Arc::new(sandbox),
            live_permissions: None,
        }
    }

    /// Construct a supervisor bound to a shared [`LivePermissionStore`] so
    /// mid-run changes to `sandbox_mode` / `scrub_sensitive_env` / `sandbox_paths`
    /// take effect immediately for subsequent child processes.
    pub fn with_live_permissions(store: Arc<LivePermissionStore>) -> Self {
        let sandbox = store.sandbox_spec();
        Self {
            children: HashMap::new(),
            child_supervisors: Vec::new(),
            sandbox,
            live_permissions: Some(store),
        }
    }

    fn effective_sandbox(&self) -> Arc<OsSandboxSpec> {
        if let Some(ref store) = self.live_permissions {
            store.sandbox_spec()
        } else {
            Arc::clone(&self.sandbox)
        }
    }

    /// Create a dedicated child `ProcessSupervisor` linked to `parent`.
    ///
    /// Lock ordering invariant: always parent -> child (never child -> parent).
    pub fn spawn_child(
        parent: &Arc<parking_lot::Mutex<ProcessSupervisor>>,
    ) -> Arc<parking_lot::Mutex<ProcessSupervisor>> {
        let mut guard = parent.lock();
        let child = Arc::new(parking_lot::Mutex::new(ProcessSupervisor {
            children: HashMap::new(),
            child_supervisors: Vec::new(),
            sandbox: Arc::clone(&guard.sandbox),
            live_permissions: guard.live_permissions.clone(),
        }));
        guard
            .child_supervisors
            .retain(|weak| weak.strong_count() > 0);
        guard.child_supervisors.push(Arc::downgrade(&child));
        child
    }

    /// Number of currently tracked (alive) direct child processes.
    pub fn active_count(&self) -> usize {
        self.children.len()
    }

    /// Total number of tracked child processes across this supervisor and all
    /// live descendant supervisors.
    pub fn active_tree_count(&self) -> usize {
        let direct = self.children.len();
        let nested: usize = self
            .child_supervisors
            .iter()
            .filter_map(Weak::upgrade)
            .map(|child| child.lock().active_tree_count())
            .sum();
        direct + nested
    }

    /// Spawn a platform shell command under supervision.
    ///
    /// Windows: PowerShell; Unix: `sh -c`. The command runs in its own process
    /// group (Unix) so that `kill` can terminate the entire process tree
    /// (including piped commands like `a | b`).
    pub fn spawn_shell(&mut self, command: &str, cwd: &str) -> Result<String> {
        let sandbox = self.effective_sandbox();
        let mut cmd = crate::permission::build_sandboxed_shell_command(command, cwd, &sandbox);
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(false); // we manage lifecycle ourselves

        self.apply_process_group(&mut cmd);

        let child = cmd.spawn().with_context(|| {
            format!(
                "failed to spawn {} command: {command}",
                crate::runtime::platform_shell::shell_label()
            )
        })?;

        let label = format!("shell: {}", truncate_label(command, 80));
        Ok(self.track_child(child, label))
    }

    /// Backward-compatible alias for [`Self::spawn_shell`].
    #[deprecated(note = "use spawn_shell instead")]
    pub fn spawn_bash(&mut self, command: &str, cwd: &str) -> Result<String> {
        self.spawn_shell(command, cwd)
    }

    /// Spawn an arbitrary command with piped stdin (used by stateful REPL / stdio tools).
    pub fn spawn_process(
        &mut self,
        program: &str,
        args: &[String],
        cwd: Option<&str>,
    ) -> Result<String> {
        self.spawn_process_with_stdin(program, args, cwd, false)
    }

    /// Spawn an arbitrary command, optionally binding stdin to `Stdio::null()` so
    /// non-interactive scripts/commands get immediate EOF instead of hanging.
    pub fn spawn_process_with_stdin(
        &mut self,
        program: &str,
        args: &[String],
        cwd: Option<&str>,
        stdin_null: bool,
    ) -> Result<String> {
        let sandbox = self.effective_sandbox();
        let mut cmd = crate::permission::build_sandboxed_command(program, args, cwd, &sandbox);
        cmd.stdin(if stdin_null {
            std::process::Stdio::null()
        } else {
            std::process::Stdio::piped()
        })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(false);

        self.apply_process_group(&mut cmd);

        let child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn process: {program} {args:?}"))?;

        let label = format!("{}: {}", program, args.join(" "));
        Ok(self.track_child(child, label))
    }

    fn track_child(&mut self, child: Child, label: String) -> String {
        let pid = child.id();
        let pgid = self.derive_pgid(pid);
        let child_id = Uuid::new_v4().to_string();

        tracing::debug!(child_id = %child_id, pid = ?pid, pgid = ?pgid, label = %label, "spawned supervised process");

        self.children
            .insert(child_id.clone(), SupervisedChild::from_child(child, pgid, label));
        child_id
    }

    /// Get a mutable reference to a tracked child (to take stdin/stdout).
    pub fn get_child(&mut self, child_id: &str) -> Option<&mut SupervisedChild> {
        self.children.get_mut(child_id)
    }

    /// Kill a specific child process (and its process group) and remove it.
    pub fn kill(&mut self, child_id: &str) -> Result<()> {
        let mut sc = match self.children.remove(child_id) {
            Some(c) => c,
            None => return Ok(()), // already gone
        };
        self.kill_child(&mut sc, "explicit kill")?;
        Ok(())
    }

    /// Kill all tracked child processes and cascade to live descendant
    /// supervisors. Called on cancel / drop.
    pub fn kill_all(&mut self) {
        if !self.children.is_empty() {
            let count = self.children.len();
            tracing::info!(count, "killing all supervised processes");

            let ids: Vec<String> = self.children.keys().cloned().collect();
            for id in ids {
                if let Some(mut sc) = self.children.remove(&id) {
                    if let Err(e) = self.kill_child(&mut sc, "kill_all") {
                        tracing::warn!(child_id = %id, error = %e, "failed to kill child");
                    }
                }
            }
        }

        // Cascade to live descendant supervisors (parent -> child lock order).
        let live_children: Vec<Arc<parking_lot::Mutex<ProcessSupervisor>>> = self
            .child_supervisors
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        self.child_supervisors
            .retain(|weak| weak.strong_count() > 0);
        for child_sup in live_children {
            child_sup.lock().kill_all();
        }
    }

    /// Clean-exit shutdown: SIGKILL every direct process group AND descendant
    /// supervisor, then asynchronously reap every child process up to
    /// `reap_timeout` so zero zombie PIDs and zero detached reaper tasks
    /// outlive the exiting subagent or Run.
    pub fn kill_all_and_reap(
        sup: &Arc<parking_lot::Mutex<ProcessSupervisor>>,
        reap_timeout: Duration,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let (direct_children, nested_supervisors) = {
                let mut guard = sup.lock();
                let direct: Vec<SupervisedChild> = guard.children.drain().map(|(_, v)| v).collect();
                let nested: Vec<Arc<parking_lot::Mutex<ProcessSupervisor>>> = guard
                    .child_supervisors
                    .iter()
                    .filter_map(Weak::upgrade)
                    .collect();
                guard
                    .child_supervisors
                    .retain(|weak| weak.strong_count() > 0);
                (direct, nested)
            };

            // 1. Send immediate SIGKILL to all direct process groups first.
            let mut reap_targets = Vec::with_capacity(direct_children.len());
            for sc in direct_children {
                #[cfg(unix)]
                if let Some(pgid) = sc.pgid {
                    // SAFETY: each child was spawned with `process_group(0)` so pgid == pid.
                    unsafe {
                        libc::killpg(pgid, libc::SIGKILL);
                    }
                }
                // Fast synchronous reap attempt if already exited.
                let mut needs_async_wait = false;
                match sc.child.try_lock() {
                    Ok(mut guard) => {
                        if let Some(ref mut child) = *guard {
                            let _ = child.start_kill();
                            match child.try_wait() {
                                Ok(Some(status)) => {
                                    let code = status.code().unwrap_or(-1);
                                    *guard = None;
                                    let _ = sc.exit_tx.send(Some(code));
                                }
                                Ok(None) => needs_async_wait = true,
                                Err(_) => {
                                    *guard = None;
                                    let _ = sc.exit_tx.send(Some(-1));
                                }
                            }
                        }
                    }
                    Err(_) => needs_async_wait = true,
                }
                if needs_async_wait {
                    reap_targets.push((sc.child, sc.exit_tx));
                }
            }

            // 2. Reap remaining direct children concurrently with a bounded deadline.
            if !reap_targets.is_empty() {
                let reap_all = futures::future::join_all(reap_targets.into_iter().map(
                    |(child_arc, exit_tx)| async move {
                        let mut guard = child_arc.lock().await;
                        if let Some(ref mut child) = *guard {
                            let _ = child.start_kill();
                            let code = match child.wait().await {
                                Ok(status) => status.code().unwrap_or(-1),
                                Err(_) => -1,
                            };
                            *guard = None;
                            let _ = exit_tx.send(Some(code));
                        }
                    },
                ));
                let _ = tokio::time::timeout(reap_timeout, reap_all).await;
            }

            // 3. Recurse into all live descendant supervisors concurrently.
            if !nested_supervisors.is_empty() {
                futures::future::join_all(
                    nested_supervisors
                        .iter()
                        .map(|child_sup| Self::kill_all_and_reap(child_sup, reap_timeout)),
                )
                .await;
            }
        })
    }

    /// Kill a single child: SIGKILL the process group, kill direct child, and
    /// reap zombies (synchronously if already exited, else via a short async reaper
    /// task when a Tokio runtime is available).
    fn kill_child(&self, sc: &mut SupervisedChild, reason: &str) -> Result<()> {
        // 1. Kill the process group (SIGKILL — we're tearing down).
        #[cfg(unix)]
        if let Some(pgid) = sc.pgid {
            tracing::debug!(pgid, reason, "sending SIGKILL to process group");
            // SAFETY: killpg with SIGKILL on a valid pgid is safe.
            unsafe {
                libc::killpg(pgid, libc::SIGKILL);
            }
        }

        // 2. Also kill the direct child (belt-and-suspenders, and for non-Unix)
        //    and reap if it has already exited.
        let mut needs_async_reap = false;
        match sc.child.try_lock() {
            Ok(mut guard) => {
                if let Some(ref mut child) = *guard {
                    // start_kill is non-async, safe to call in sync context (incl. Drop)
                    let _ = child.start_kill();
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            let code = status.code().unwrap_or(-1);
                            *guard = None;
                            let _ = sc.exit_tx.send(Some(code));
                        }
                        Ok(None) => {
                            needs_async_reap = true;
                        }
                        Err(_) => {
                            *guard = None;
                            let _ = sc.exit_tx.send(Some(-1));
                        }
                    }
                }
            }
            Err(_) => {
                // Waiter currently holds the async lock; schedule a reap fallback
                // once the lock is released (e.g. after future cancellation).
                needs_async_reap = true;
            }
        }

        if needs_async_reap
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let child_arc = sc.child.clone();
            let exit_tx = sc.exit_tx.clone();
            handle.spawn(async move {
                let mut guard = child_arc.lock().await;
                if let Some(ref mut child) = *guard {
                    let _ = child.start_kill();
                    let code = match tokio::time::timeout(
                        std::time::Duration::from_secs(2),
                        child.wait(),
                    )
                    .await
                    {
                        Ok(Ok(status)) => status.code().unwrap_or(-1),
                        _ => -1,
                    };
                    *guard = None;
                    let _ = exit_tx.send(Some(code));
                }
            });
        }

        Ok(())
    }

    /// On Unix, place the child in a new process group so we can kill the
    /// entire tree later. `process_group(0)` calls `setpgid(0, 0)` in the
    /// child, making it a process group leader (pgid == pid).
    #[cfg(unix)]
    fn apply_process_group(&self, cmd: &mut tokio::process::Command) {
        cmd.process_group(0);
    }

    #[cfg(not(unix))]
    fn apply_process_group(&self, _cmd: &mut tokio::process::Command) {
        // Windows: process groups are handled via Job Objects (future work).
    }

    /// Derive the process group ID from the PID.
    /// With `process_group(0)`, the child becomes its own group leader,
    /// so pgid == pid.
    #[cfg(unix)]
    fn derive_pgid(&self, pid: Option<u32>) -> Option<i32> {
        pid.map(|p| p as i32)
    }

    #[cfg(not(unix))]
    fn derive_pgid(&self, _pid: Option<u32>) -> Option<i32> {
        None
    }
}

impl Default for ProcessSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ProcessSupervisor {
    fn drop(&mut self) {
        // RAII safety net: even if cancel_and_cleanup wasn't called,
        // dropping the supervisor kills everything (and descendants).
        if !self.children.is_empty() || !self.child_supervisors.is_empty() {
            self.kill_all();
        }
    }
}

fn truncate_label(s: &str, max: usize) -> &str {
    if s.len() <= max {
        s
    } else {
        let end = s.floor_char_boundary(max);
        &s[..end]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    const LONG_SLEEP: &str = "Start-Sleep -Seconds 100";
    #[cfg(not(windows))]
    const LONG_SLEEP: &str = "sleep 100";

    #[tokio::test]
    async fn spawn_and_kill_shell() {
        let mut sup = ProcessSupervisor::new();
        // Long sleep would hang if not killed — we kill it immediately.
        let id = sup.spawn_shell(LONG_SLEEP, ".").unwrap();
        assert_eq!(sup.active_count(), 1);
        sup.kill(&id).unwrap();
        assert_eq!(sup.active_count(), 0);
    }

    #[tokio::test]
    async fn kill_all_clears_everything() {
        let mut sup = ProcessSupervisor::new();
        let _id1 = sup.spawn_shell(LONG_SLEEP, ".").unwrap();
        let _id2 = sup.spawn_shell(LONG_SLEEP, ".").unwrap();
        assert_eq!(sup.active_count(), 2);
        sup.kill_all();
        assert_eq!(sup.active_count(), 0);
    }

    #[tokio::test]
    async fn drop_kills_all_processes() {
        let mut sup = ProcessSupervisor::new();
        let _id = sup.spawn_shell(LONG_SLEEP, ".").unwrap();
        assert_eq!(sup.active_count(), 1);
        // Drop should kill the process without hanging.
        drop(sup);
    }

    #[tokio::test]
    async fn quick_command_completes() {
        let mut sup = ProcessSupervisor::new();
        let id = sup.spawn_shell("echo hello", ".").unwrap();
        let child = sup.get_child(&id).unwrap();
        // Take stdout and read it
        let _stdout = child.take_stdout();
        // Let it finish
        let _ = child.wait().await;
    }

    #[test]
    fn kill_nonexistent_is_ok() {
        let mut sup = ProcessSupervisor::new();
        // Killing a non-existent id should be a no-op, not an error.
        sup.kill("does-not-exist").unwrap();
    }

    #[test]
    fn truncate_label_works() {
        assert_eq!(truncate_label("short", 10), "short");
        assert_eq!(truncate_label("a very long command line", 10), "a very lon");
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn child_supervisor_isolation_and_parent_cascade_and_reap() {
        let dir = tempfile::tempdir().unwrap();
        let pid_a_file = dir.path().join("child_a.pid");
        let pid_b_file = dir.path().join("child_b.pid");

        let parent = Arc::new(parking_lot::Mutex::new(ProcessSupervisor::new()));
        let child_a = ProcessSupervisor::spawn_child(&parent);
        let child_b = ProcessSupervisor::spawn_child(&parent);

        let parent_id = parent.lock().spawn_shell("sleep 30", ".").unwrap();
        let cmd_a = format!("sleep 30 & echo $! > {}; wait", pid_a_file.display());
        let cmd_b = format!("sleep 30 & echo $! > {}; wait", pid_b_file.display());
        let _id_a = child_a.lock().spawn_shell(&cmd_a, ".").unwrap();
        let _id_b = child_b.lock().spawn_shell(&cmd_b, ".").unwrap();

        let wait_pid = |path: std::path::PathBuf| async move {
            for _ in 0..80 {
                if let Ok(s) = std::fs::read_to_string(&path)
                    && let Ok(p) = s.trim().parse::<libc::pid_t>()
                {
                    return p;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            panic!("timed out waiting for grandchild pid at {}", path.display());
        };
        let pid_a = wait_pid(pid_a_file).await;
        let pid_b = wait_pid(pid_b_file).await;

        assert_eq!(parent.lock().active_tree_count(), 3);

        // Exiting child_a kills & reaps ONLY child_a's process tree; parent and child_b stay alive.
        ProcessSupervisor::kill_all_and_reap(&child_a, Duration::from_millis(500)).await;
        assert_eq!(child_a.lock().active_count(), 0);
        assert_eq!(parent.lock().active_tree_count(), 2);

        let mut a_dead = false;
        for _ in 0..20 {
            if unsafe { libc::kill(pid_a, 0) } != 0 {
                a_dead = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(a_dead, "child_a grandchild {pid_a} should be dead");
        assert_eq!(
            unsafe { libc::kill(pid_b, 0) },
            0,
            "sibling child_b grandchild {pid_b} must remain alive"
        );
        assert!(
            parent
                .lock()
                .get_child(&parent_id)
                .is_some_and(|c| !c.try_is_exited()),
            "parent process must remain alive"
        );

        // Parent kill_all_and_reap cascades to child_b too.
        ProcessSupervisor::kill_all_and_reap(&parent, Duration::from_millis(500)).await;
        assert_eq!(parent.lock().active_tree_count(), 0);
        assert_eq!(child_b.lock().active_count(), 0);

        let mut b_dead = false;
        for _ in 0..20 {
            if unsafe { libc::kill(pid_b, 0) } != 0 {
                b_dead = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(b_dead, "child_b grandchild {pid_b} should be killed by parent cascade");
    }
}
