use anyhow::{Context, Result};
use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::sync::Arc;

use super::{Tool, ToolUpdateFn};
use crate::runtime::ProcessSupervisor;
use crate::runtime::platform_shell::{self, shell_command};
use crate::runtime::supervisor::SupervisedChildGuard;
use crate::types::EventSender;

/// RAII process-group kill guard for the legacy (unsupervised) shell path.
/// Ensures that if the tool future is dropped mid-execution (e.g. via
/// `tokio::select!` cancellation), grandchildren in the spawned process group
/// are killed immediately instead of becoming orphans.
struct LegacyPgidGuard {
    pid: Option<u32>,
}

impl LegacyPgidGuard {
    fn new(pid: Option<u32>) -> Self {
        Self { pid }
    }

    fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for LegacyPgidGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.pid.take() {
            // SAFETY: legacy child was spawned with `process_group(0)` so pgid == pid.
            unsafe {
                libc::killpg(pid as i32, libc::SIGKILL);
            }
        }
    }
}

/// Shell tool with optional process supervision.
///
/// When `supervisor` is `Some`, child processes are spawned via the
/// [`ProcessSupervisor`], which places them in their own process group.
/// This ensures that `kill_all()` can terminate the entire process tree
/// (including piped commands) on cancel — no orphan processes.
///
/// When `supervisor` is `None` (legacy path), falls back to direct
/// `tokio::process::Command` with `kill_on_drop(true)`.
///
/// On Windows the interpreter is PowerShell; on Unix it is `sh -c`.
pub struct ShellTool {
    supervisor: Option<Arc<Mutex<ProcessSupervisor>>>,
    /// Default working directory (from Run's working_dir).
    default_working_dir: Option<String>,
}

impl Default for ShellTool {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellTool {
    pub fn new() -> Self {
        Self {
            supervisor: None,
            default_working_dir: None,
        }
    }

    /// Create a ShellTool backed by a ProcessSupervisor for process-group
    /// kill semantics. Used by the runtime Run path.
    pub fn with_supervisor(
        supervisor: Arc<Mutex<ProcessSupervisor>>,
        default_working_dir: Option<String>,
    ) -> Self {
        Self {
            supervisor: Some(supervisor),
            default_working_dir,
        }
    }

    /// Create an unsupervised ShellTool with a default working directory.
    /// Used by subagents so their shell commands execute in the subagent's
    /// working directory without relying on the process-global CWD (which
    /// would race with concurrent subagents).
    pub fn with_default_working_dir(default_working_dir: Option<String>) -> Self {
        Self {
            supervisor: None,
            default_working_dir,
        }
    }
}

#[async_trait]
impl Tool for ShellTool {
    fn name(&self) -> &str {
        "shell"
    }

    fn description(&self) -> &str {
        #[cfg(windows)]
        {
            "Execute a PowerShell command and return stdout/stderr. Use PowerShell syntax \
             (e.g. Get-ChildItem, Get-Content, Select-String). Timeout: 60 seconds."
        }
        #[cfg(not(windows))]
        {
            "Execute a shell command via sh -c and return stdout/stderr. Use with caution. \
             Timeout: 60 seconds."
        }
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": format!(
                        "The {} command to execute",
                        platform_shell::shell_label()
                    )
                },
                "working_dir": {
                    "type": "string",
                    "description": "Working directory for the command (default: current directory)"
                },
                "timeout_secs": {
                    "type": "integer",
                    "description": "Timeout in seconds (default: 60)"
                }
            },
            "required": ["command"]
        })
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    fn has_static_schema(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> Result<String> {
        self.execute_with_stream(args, None, None).await
    }

    async fn execute_with_stream(
        &self,
        args: Value,
        on_update: Option<ToolUpdateFn>,
        _event_sender: Option<EventSender>,
    ) -> Result<String> {
        let command = args["command"]
            .as_str()
            .context("missing 'command'")?
            .to_string();
        let working_dir = args["working_dir"]
            .as_str()
            .map(|s| s.to_string())
            .or_else(|| self.default_working_dir.clone())
            .unwrap_or_else(|| ".".to_string());
        let timeout_secs = args["timeout_secs"].as_u64().unwrap_or(60).clamp(1, 600);

        self.run_shell(&command, &working_dir, timeout_secs, on_update)
            .await
    }
}

impl ShellTool {
    async fn run_shell(
        &self,
        command: &str,
        working_dir: &str,
        timeout_secs: u64,
        on_update: Option<ToolUpdateFn>,
    ) -> Result<String> {
        // ── Supervised path (runtime Run) ──────────────────────────
        if let Some(ref sup) = self.supervisor {
            return self
                .run_shell_supervised(sup, command, working_dir, timeout_secs, on_update)
                .await;
        }

        // ── Legacy path (old Agent) ────────────────────────────────
        self.run_shell_legacy(command, working_dir, timeout_secs, on_update)
            .await
    }

    /// Supervised execution: spawn via ProcessSupervisor (process group),
    /// stream stdout/stderr into shared accumulators, await exit without polling,
    /// and kill the process group with partial output on timeout.
    async fn run_shell_supervised(
        &self,
        sup: &Arc<Mutex<ProcessSupervisor>>,
        command: &str,
        working_dir: &str,
        timeout_secs: u64,
        on_update: Option<ToolUpdateFn>,
    ) -> Result<String> {
        let child_id = {
            let mut supervisor = sup.lock();
            supervisor.spawn_shell(command, working_dir)?
        };
        // Ensure dropping this future on cancel immediately kills the process group.
        let mut child_guard = SupervisedChildGuard::new(sup.clone(), child_id.clone());

        let (stdout_handle, stderr_handle, mut wait_handle) = {
            let mut supervisor = sup.lock();
            let child = supervisor
                .get_child(&child_id)
                .ok_or_else(|| anyhow::anyhow!("child disappeared after spawn"))?;
            (
                child.take_stdout(),
                child.take_stderr(),
                child.waiter(),
            )
        };

        let stdout_acc = Arc::new(Mutex::new(Vec::<u8>::new()));
        let stderr_acc = Arc::new(Mutex::new(Vec::<u8>::new()));

        let stdout_fut = {
            let acc = stdout_acc.clone();
            let cb = on_update.clone();
            async move {
                if let Some(stdout) = stdout_handle {
                    read_stream_into(stdout, acc, cb, "stdout").await;
                }
            }
        };

        let stderr_fut = {
            let acc = stderr_acc.clone();
            async move {
                if let Some(stderr) = stderr_handle {
                    read_stream_into(stderr, acc, None, "stderr").await;
                }
            }
        };

        let timed = tokio::time::timeout(
            std::time::Duration::from_secs(timeout_secs),
            async {
                let (_, _, exit_code) = tokio::join!(stdout_fut, stderr_fut, wait_handle.wait_exit());
                exit_code
            },
        )
        .await;

        match timed {
            Ok(exit_code) => {
                child_guard.disarm();
                {
                    let mut supervisor = sup.lock();
                    if let Err(e) = supervisor.kill(&child_id) {
                        tracing::warn!(error = %e, "failed to clean up child process");
                    }
                }
                let stdout_str = String::from_utf8_lossy(&stdout_acc.lock()).into_owned();
                let stderr_str = String::from_utf8_lossy(&stderr_acc.lock()).into_owned();
                Ok(format_shell_output(stdout_str, &stderr_str, exit_code))
            }
            Err(_elapsed) => {
                child_guard.disarm();
                {
                    let mut supervisor = sup.lock();
                    if let Err(e) = supervisor.kill(&child_id) {
                        tracing::warn!(error = %e, "failed to kill timed-out child process group");
                    }
                }
                // Reap the killed direct child so its PID disappears immediately.
                let _ = tokio::time::timeout(
                    std::time::Duration::from_millis(500),
                    wait_handle.wait_exit(),
                )
                .await;

                let stdout_str = String::from_utf8_lossy(&stdout_acc.lock()).into_owned();
                let stderr_str = String::from_utf8_lossy(&stderr_acc.lock()).into_owned();
                Err(anyhow::anyhow!(format_timeout_error(
                    timeout_secs,
                    &stdout_str,
                    &stderr_str
                )))
            }
        }
    }

    /// Legacy execution: direct tokio::process::Command with stdin=null, process group,
    /// shared stdout/stderr accumulators, and explicit kill + partial output on timeout.
    async fn run_shell_legacy(
        &self,
        command: &str,
        working_dir: &str,
        timeout_secs: u64,
        on_update: Option<ToolUpdateFn>,
    ) -> Result<String> {
        let mut cmd = shell_command(command);
        cmd.current_dir(working_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        crate::permission::apply_env_scrubbing(
            &mut cmd,
            &crate::permission::OsSandboxSpec::default(),
        );
        #[cfg(unix)]
        cmd.process_group(0);

        let mut child = cmd.spawn().with_context(|| {
            format!("failed to spawn {} command", platform_shell::shell_label())
        })?;
        let mut pgid_guard = LegacyPgidGuard::new(child.id());

        let stdout_handle = child.stdout.take();
        let stderr_handle = child.stderr.take();

        let stdout_acc = Arc::new(Mutex::new(Vec::<u8>::new()));
        let stderr_acc = Arc::new(Mutex::new(Vec::<u8>::new()));

        let stdout_fut = {
            let acc = stdout_acc.clone();
            let cb = on_update.clone();
            async move {
                if let Some(stdout) = stdout_handle {
                    read_stream_into(stdout, acc, cb, "stdout").await;
                }
            }
        };

        let stderr_fut = {
            let acc = stderr_acc.clone();
            async move {
                if let Some(stderr) = stderr_handle {
                    read_stream_into(stderr, acc, None, "stderr").await;
                }
            }
        };

        let timed = tokio::time::timeout(
            std::time::Duration::from_secs(timeout_secs),
            async {
                let (_, _, status) = tokio::join!(stdout_fut, stderr_fut, child.wait());
                status.map(|s| s.code().unwrap_or(-1)).unwrap_or(-1)
            },
        )
        .await;

        match timed {
            Ok(exit_code) => {
                pgid_guard.disarm();
                let stdout_str = String::from_utf8_lossy(&stdout_acc.lock()).into_owned();
                let stderr_str = String::from_utf8_lossy(&stderr_acc.lock()).into_owned();
                Ok(format_shell_output(stdout_str, &stderr_str, exit_code))
            }
            Err(_elapsed) => {
                pgid_guard.disarm();
                #[cfg(unix)]
                if let Some(pid) = child.id() {
                    // SAFETY: child was placed in its own process group (`process_group(0)`).
                    unsafe {
                        libc::killpg(pid as i32, libc::SIGKILL);
                    }
                }
                let _ = child.start_kill();
                let _ = tokio::time::timeout(
                    std::time::Duration::from_millis(500),
                    child.wait(),
                )
                .await;

                let stdout_str = String::from_utf8_lossy(&stdout_acc.lock()).into_owned();
                let stderr_str = String::from_utf8_lossy(&stderr_acc.lock()).into_owned();
                Err(anyhow::anyhow!(format_timeout_error(
                    timeout_secs,
                    &stdout_str,
                    &stderr_str
                )))
            }
        }
    }
}

async fn read_stream_into<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    acc: Arc<Mutex<Vec<u8>>>,
    on_update: Option<ToolUpdateFn>,
    label: &str,
) {
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 4096];
    let mut pending_utf8 = Vec::new();
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                let chunk = &buf[..n];
                acc.lock().extend_from_slice(chunk);
                if let Some(ref cb) = on_update {
                    pending_utf8.extend_from_slice(chunk);
                    emit_utf8_chunks(&mut pending_utf8, cb, false);
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "{label} read error in shell");
                break;
            }
        }
    }
    if let Some(ref cb) = on_update
        && !pending_utf8.is_empty()
    {
        emit_utf8_chunks(&mut pending_utf8, cb, true);
    }
}

fn emit_utf8_chunks(pending: &mut Vec<u8>, cb: &ToolUpdateFn, flush_tail: bool) {
    loop {
        match std::str::from_utf8(pending) {
            Ok(s) => {
                if !s.is_empty() {
                    cb(s);
                }
                pending.clear();
                break;
            }
            Err(e) => {
                let valid = e.valid_up_to();
                if valid > 0 {
                    if let Ok(s) = std::str::from_utf8(&pending[..valid]) {
                        cb(s);
                    }
                    pending.drain(..valid);
                    continue;
                }
                match e.error_len() {
                    Some(len) => {
                        cb("\u{FFFD}");
                        pending.drain(..len);
                    }
                    None => {
                        if flush_tail && !pending.is_empty() {
                            cb(&String::from_utf8_lossy(pending));
                            pending.clear();
                        }
                        break;
                    }
                }
            }
        }
    }
}

fn format_shell_output(stdout_str: String, stderr_str: &str, exit_code: i32) -> String {
    let mut result = stdout_str;
    if !stderr_str.is_empty() {
        result.push_str("\n--- stderr ---\n");
        result.push_str(stderr_str);
    }
    if exit_code != 0 {
        result.push_str(&format!("\n[exit code: {exit_code}]"));
    }
    result
}

fn format_timeout_error(timeout_secs: u64, stdout: &str, stderr: &str) -> String {
    let mut msg = format!("[Command timed out after {timeout_secs}s — process group killed]");
    if !stdout.is_empty() {
        msg.push_str("\n--- partial stdout ---\n");
        msg.push_str(stdout.trim_end_matches('\n'));
    }
    if !stderr.is_empty() {
        msg.push_str("\n--- partial stderr ---\n");
        msg.push_str(stderr.trim_end_matches('\n'));
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool() -> ShellTool {
        ShellTool::new()
    }

    #[tokio::test]
    async fn test_shell_echo_hello() {
        let out = tool()
            .execute(json!({"command": "echo hello"}))
            .await
            .unwrap();
        assert!(out.contains("hello"));
        assert!(!out.contains("exit code"));
    }

    #[tokio::test]
    async fn test_shell_nonzero_exit_code_is_propagated() {
        let out = tool().execute(json!({"command": "exit 42"})).await.unwrap();
        assert!(
            out.contains("42"),
            "exit code 42 should be in output: {out}"
        );
    }

    #[tokio::test]
    async fn test_shell_captures_stderr() {
        #[cfg(windows)]
        let command = "[Console]::Error.WriteLine('err')";
        #[cfg(not(windows))]
        let command = "echo err >&2; true";

        let out = tool().execute(json!({"command": command})).await.unwrap();
        assert!(out.contains("err"), "stderr should be captured: {out}");
    }

    #[tokio::test]
    async fn test_shell_timeout_returns_error() {
        #[cfg(windows)]
        let command = "Start-Sleep -Seconds 10";
        #[cfg(not(windows))]
        let command = "sleep 10";

        let res = tool()
            .execute(json!({
                "command": command,
                "timeout_secs": 1
            }))
            .await;
        assert!(res.is_err(), "sleep with 1s timeout should time out");
    }

    #[tokio::test]
    async fn test_shell_working_dir_override() {
        #[cfg(windows)]
        {
            let tmp = std::env::temp_dir();
            let tmp_str = tmp.to_string_lossy().to_string();
            let out = tool()
                .execute(json!({
                    "command": "(Get-Location).Path",
                    "working_dir": tmp_str
                }))
                .await
                .unwrap();
            // PowerShell may normalize path casing / separators
            let normalized_out = out.replace('/', "\\").to_lowercase();
            let normalized_tmp = tmp_str.replace('/', "\\").to_lowercase();
            assert!(
                normalized_out.contains(&normalized_tmp)
                    || normalized_out.contains(&normalized_tmp.trim_end_matches('\\').to_string()),
                "pwd should report temp dir: out={out}, tmp={tmp_str}"
            );
        }
        #[cfg(not(windows))]
        {
            if !std::path::Path::new("/tmp").exists() {
                return;
            }
            let out = tool()
                .execute(json!({
                    "command": "pwd",
                    "working_dir": "/tmp"
                }))
                .await
                .unwrap();
            assert!(out.contains("/tmp"), "pwd should report /tmp: {out}");
        }
    }

    #[tokio::test]
    async fn test_shell_default_working_dir_from_tool() {
        #[cfg(windows)]
        {
            let tmp = std::env::temp_dir();
            let tmp_str = tmp.to_string_lossy().to_string();
            let t = ShellTool::with_default_working_dir(Some(tmp_str.clone()));
            let out = t
                .execute(json!({"command": "(Get-Location).Path"}))
                .await
                .unwrap();
            let normalized_out = out.replace('/', "\\").to_lowercase();
            let normalized_tmp = tmp_str.replace('/', "\\").to_lowercase();
            assert!(
                normalized_out.contains(&normalized_tmp)
                    || normalized_out.contains(&normalized_tmp.trim_end_matches('\\').to_string()),
                "default working_dir should apply: out={out}, tmp={tmp_str}"
            );
        }
        #[cfg(not(windows))]
        {
            if !std::path::Path::new("/tmp").exists() {
                return;
            }
            let t = ShellTool::with_default_working_dir(Some("/tmp".to_string()));
            let out = t.execute(json!({"command": "pwd"})).await.unwrap();
            assert!(
                out.contains("/tmp"),
                "default working_dir should apply: {out}"
            );
        }
    }

    #[tokio::test]
    async fn test_shell_missing_command_errors() {
        let res = tool().execute(json!({})).await;
        assert!(res.is_err(), "missing 'command' should error");
    }

    #[tokio::test]
    async fn test_shell_multiline_output_preserved() {
        #[cfg(windows)]
        let command = "Write-Output \"a`nb`nc\"";
        #[cfg(not(windows))]
        let command = "printf 'a\\nb\\nc\\n'";

        let out = tool().execute(json!({"command": command})).await.unwrap();
        assert!(out.contains("a") && out.contains("b") && out.contains("c"));
    }

    #[tokio::test]
    async fn test_shell_stream_updates_include_newlines() {
        use std::sync::{Arc, Mutex};
        #[cfg(windows)]
        let command = "Write-Output \"a`nb`nc\"";
        #[cfg(not(windows))]
        let command = "printf 'a\\nb\\nc\\n'";

        let chunks = Arc::new(Mutex::new(Vec::<String>::new()));
        let chunks_cb = chunks.clone();
        let on_update: super::super::ToolUpdateFn = Arc::new(move |partial: &str| {
            chunks_cb.lock().unwrap().push(partial.to_string());
        });

        let out = tool()
            .execute_with_stream(json!({ "command": command }), Some(on_update), None)
            .await
            .unwrap();

        let streamed = chunks.lock().unwrap().join("");
        // Streaming concatenation should preserve line breaks the same way as final output.
        assert!(
            streamed.contains('\n'),
            "streamed chunks must include newlines, got: {streamed:?}"
        );
        assert!(
            !streamed.replace('\n', "").contains("ab") || streamed.contains("a\nb"),
            "lines must not be glued together: {streamed:?}"
        );
        assert!(out.contains("a\n") || out.contains("a\r\n") || out.lines().any(|l| l == "a"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn test_shell_supervised_timeout_kills_group_and_returns_partial_output() {
        let sup = Arc::new(Mutex::new(ProcessSupervisor::new()));
        let t = ShellTool::with_supervisor(sup.clone(), None);
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("child.pid");
        let command = format!(
            "printf 'partial-stdout-marker\\n'; printf 'partial-stderr-marker\\n' >&2; sleep 30 & echo $! > {}; wait",
            pid_file.display()
        );
        let t0 = std::time::Instant::now();
        let err = t
            .execute(json!({
                "command": command,
                "timeout_secs": 1
            }))
            .await
            .unwrap_err();
        let elapsed = t0.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(3),
            "timeout took too long: {elapsed:?}"
        );
        let msg = err.to_string();
        assert!(
            msg.contains("timed out after 1s") && msg.contains("process group killed"),
            "unexpected timeout message: {msg}"
        );
        assert!(
            msg.contains("partial-stdout-marker"),
            "partial stdout missing from timeout message: {msg}"
        );
        assert!(
            msg.contains("partial-stderr-marker"),
            "partial stderr missing from timeout message: {msg}"
        );
        assert_eq!(sup.lock().active_count(), 0);

        if let Ok(pid_str) = std::fs::read_to_string(&pid_file)
            && let Ok(pid) = pid_str.trim().parse::<libc::pid_t>()
        {
            // Give init/launchd a brief window to reap the killed grandchild.
            let mut alive = true;
            for _ in 0..20 {
                if unsafe { libc::kill(pid, 0) } != 0 {
                    alive = false;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            assert!(!alive, "grandchild process {pid} should be dead after killpg");
        }
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn test_shell_legacy_timeout_kills_group_and_returns_partial_stdout() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("legacy.pid");
        let command = format!(
            "printf 'legacy-partial\\n'; sleep 30 & echo $! > {}; wait",
            pid_file.display()
        );
        let t0 = std::time::Instant::now();
        let err = tool()
            .execute(json!({
                "command": command,
                "timeout_secs": 1
            }))
            .await
            .unwrap_err();
        assert!(t0.elapsed() < std::time::Duration::from_secs(3));
        let msg = err.to_string();
        assert!(msg.contains("timed out after 1s"), "msg={msg}");
        assert!(msg.contains("legacy-partial"), "msg={msg}");

        if let Ok(pid_str) = std::fs::read_to_string(&pid_file)
            && let Ok(pid) = pid_str.trim().parse::<libc::pid_t>()
        {
            let mut alive = true;
            for _ in 0..20 {
                if unsafe { libc::kill(pid, 0) } != 0 {
                    alive = false;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            assert!(!alive, "legacy grandchild {pid} should be dead");
        }
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn test_shell_stdin_is_null_eof_immediate() {
        let sup = Arc::new(Mutex::new(ProcessSupervisor::new()));
        let supervised = ShellTool::with_supervisor(sup, None);
        let t0 = std::time::Instant::now();
        let out = supervised
            .execute(json!({"command": "cat", "timeout_secs": 5}))
            .await
            .unwrap();
        assert!(out.is_empty());
        assert!(t0.elapsed() < std::time::Duration::from_secs(2));

        let t1 = std::time::Instant::now();
        let out2 = tool()
            .execute(json!({"command": "cat", "timeout_secs": 5}))
            .await
            .unwrap();
        assert!(out2.is_empty());
        assert!(t1.elapsed() < std::time::Duration::from_secs(2));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn test_shell_future_drop_kills_grandchild_for_supervised_and_legacy() {
        for supervised_mode in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let pid_file = dir.path().join("drop_grandchild.pid");
            let command = format!("sleep 30 & echo $! > {}; wait", pid_file.display());
            let sup = Arc::new(Mutex::new(ProcessSupervisor::new()));
            let tool = if supervised_mode {
                ShellTool::with_supervisor(sup.clone(), None)
            } else {
                ShellTool::new()
            };

            let handle = tokio::spawn(async move {
                let _ = tool
                    .execute(json!({ "command": command, "timeout_secs": 30 }))
                    .await;
            });

            // Wait until the grandchild PID file appears.
            let mut pid = None;
            for _ in 0..80 {
                if let Ok(s) = std::fs::read_to_string(&pid_file)
                    && let Ok(p) = s.trim().parse::<libc::pid_t>()
                {
                    pid = Some(p);
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            let pid = pid.expect("grandchild pid should be recorded");

            // Abort the task (simulates tokio::select! cancellation dropping tool future).
            handle.abort();
            let _ = handle.await;

            if supervised_mode {
                assert_eq!(sup.lock().active_count(), 0);
            }
            let mut alive = true;
            for _ in 0..30 {
                if unsafe { libc::kill(pid, 0) } != 0 {
                    alive = false;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            assert!(
                !alive,
                "grandchild {pid} must be killed immediately on future drop (supervised={supervised_mode})"
            );
        }
    }
}
