//! Stdio transport for MCP — spawns a process and communicates via line-delimited JSON.
//!
//! MCP over stdio sends each JSON-RPC message as a single line terminated by `\n`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use super::protocol::{JsonRpcRequest, JsonRpcResponse};

/// Default timeout for a single stdio MCP JSON-RPC request before treating
/// the server as hung and killing it so the next call can reconnect cleanly.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// Wraps a child process with line-delimited JSON-RPC communication.
pub struct StdioTransport {
    child: Mutex<Option<Child>>,
    /// Process group ID (matches child PID on Unix when spawned with `process_group(0)`).
    #[cfg_attr(not(unix), allow(dead_code))]
    pgid: Option<i32>,
    /// Set once a request is cancelled mid-flight, times out, or shutdown runs.
    /// Prevents later requests from reading stale/desynchronized stdout lines and
    /// signals `McpClientManager` to respawn a clean server.
    poisoned: AtomicBool,
    reader: Mutex<Option<BufReader<tokio::process::ChildStdout>>>,
    writer: Mutex<Option<tokio::process::ChildStdin>>,
    /// Serializes concurrent requests on the *same* stdio pipe so one caller never
    /// discards another caller's JSON-RPC response. Different MCP servers and
    /// HTTP/SSE transports run concurrently without waiting on this lock.
    request_lock: Mutex<()>,
    next_id: Mutex<u64>,
}

/// RAII guard that kills and poisons the MCP server if an in-flight `request`
/// future is cancelled/dropped before receiving a matching response.
struct RequestDropGuard<'a> {
    transport: &'a StdioTransport,
    armed: bool,
}

impl<'a> RequestDropGuard<'a> {
    fn new(transport: &'a StdioTransport) -> Self {
        Self {
            transport,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for RequestDropGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.transport.kill_process_group_sync();
        }
    }
}

impl StdioTransport {
    /// Spawn the process and set up stdio pipes.
    /// `env` is merged into the child process environment (stdio auth tokens, etc.).
    pub async fn spawn(
        command: &str,
        args: &[String],
        env: &HashMap<String, String>,
    ) -> Result<Self> {
        let mut cmd = Command::new(command);
        cmd.args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        #[cfg(unix)]
        {
            // Place the MCP server in its own process group so shutdown or cancellation
            // kills grandchildren spawned by launchers like `npx`, `uvx`, or `sh`.
            cmd.process_group(0);
        }
        for (k, v) in env {
            cmd.env(k, v);
        }

        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn MCP server: {} {:?}", command, args))?;

        let pgid = child.id().map(|pid| pid as i32);
        let stdout = child.stdout.take().context("Failed to capture stdout")?;
        let stdin = child.stdin.take().context("Failed to capture stdin")?;

        let reader = BufReader::new(stdout);

        Ok(Self {
            child: Mutex::new(Some(child)),
            pgid,
            poisoned: AtomicBool::new(false),
            reader: Mutex::new(Some(reader)),
            writer: Mutex::new(Some(stdin)),
            request_lock: Mutex::new(()),
            next_id: Mutex::new(1),
        })
    }

    /// Synchronously kill the MCP child and its entire process group, spawning a
    /// short bounded reaper if the process hasn't been collected immediately.
    /// Safe to call from `Drop` (including future cancellation).
    fn kill_process_group_sync(&self) {
        self.poisoned.store(true, Ordering::Release);

        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            unsafe {
                libc::killpg(pgid, libc::SIGKILL);
            }
        }

        if let Ok(mut guard) = self.child.try_lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.start_kill();
                if !matches!(child.try_wait(), Ok(Some(_))) {
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            let _ =
                                tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                        });
                    }
                }
            }
        }
    }

    /// Generate the next request ID.
    async fn next_id(&self) -> u64 {
        let mut id = self.next_id.lock().await;
        let current = *id;
        *id += 1;
        current
    }

    /// Send a JSON-RPC request and wait for the matching response using
    /// [`DEFAULT_REQUEST_TIMEOUT`].
    pub async fn request(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<JsonRpcResponse> {
        self.request_with_timeout(method, params, DEFAULT_REQUEST_TIMEOUT)
            .await
    }

    /// Send a JSON-RPC request and wait for the matching response within `timeout`.
    ///
    /// If the request times out or the calling future is cancelled/dropped mid-flight,
    /// the MCP server process group is killed and marked poisoned so subsequent calls
    /// trigger a clean reconnect instead of reading desynchronized stdout.
    pub async fn request_with_timeout(
        &self,
        method: &str,
        params: serde_json::Value,
        timeout: Duration,
    ) -> Result<JsonRpcResponse> {
        if self.poisoned.load(Ordering::Acquire) {
            anyhow::bail!("MCP transport was reset after timeout or cancellation");
        }

        let deadline = tokio::time::Instant::now() + timeout;
        // Acquire the per-stdio-server request lock BEFORE arming RequestDropGuard
        // so cancelling a queued waiter does not kill a healthy in-flight request.
        let _req_guard = tokio::time::timeout_at(deadline, self.request_lock.lock())
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "MCP request '{}' timed out waiting for stdio turn after {}s",
                    method,
                    timeout.as_secs()
                )
            })?;

        if self.poisoned.load(Ordering::Acquire) {
            anyhow::bail!("MCP transport was reset after timeout or cancellation");
        }

        let mut cancel_guard = RequestDropGuard::new(self);

        let result = tokio::time::timeout_at(deadline, async {
            let id = self.next_id().await;
            let req = JsonRpcRequest::new(id, method, params);
            let msg = serde_json::to_string(&req)? + "\n";

            // Write to stdin
            {
                let mut writer = self.writer.lock().await;
                if let Some(ref mut w) = *writer {
                    w.write_all(msg.as_bytes()).await?;
                    w.flush().await?;
                } else {
                    anyhow::bail!("MCP transport writer is closed");
                }
            }

            // Read responses until we find one with matching id
            let mut attempts = 0;
            let max_attempts = 100; // safety limit
            while attempts < max_attempts {
                let line = {
                    let mut reader = self.reader.lock().await;
                    if let Some(ref mut r) = *reader {
                        let mut buf = String::new();
                        r.read_line(&mut buf).await?;
                        if buf.is_empty() {
                            anyhow::bail!("MCP server closed stdout unexpectedly");
                        }
                        buf
                    } else {
                        anyhow::bail!("MCP transport reader is closed");
                    }
                };

                let response: JsonRpcResponse = serde_json::from_str(line.trim()).with_context(
                    || format!("Failed to parse JSON-RPC response: {}", line.trim()),
                )?;

                // Notifications (id=None) are skipped; match by id.
                if response.id == Some(id) {
                    return Ok(response);
                }

                attempts += 1;
            }

            anyhow::bail!(
                "No response received for request id {} after {} attempts",
                id,
                max_attempts
            )
        })
        .await;

        match result {
            Ok(inner) => {
                cancel_guard.disarm();
                inner
            }
            Err(_) => {
                cancel_guard.disarm();
                let _ = self.shutdown().await;
                anyhow::bail!(
                    "MCP request '{}' timed out after {}s; server killed for reconnect",
                    method,
                    timeout.as_secs()
                )
            }
        }
    }

    /// Send a notification (no response expected).
    pub async fn notify(&self, method: &str, params: serde_json::Value) -> Result<()> {
        if self.poisoned.load(Ordering::Acquire) {
            anyhow::bail!("MCP transport was reset after timeout or cancellation");
        }

        let req = JsonRpcRequest::notification(method, params);
        let msg = serde_json::to_string(&req)? + "\n";

        let mut writer = self.writer.lock().await;
        if let Some(ref mut w) = *writer {
            w.write_all(msg.as_bytes()).await?;
            w.flush().await?;
        } else {
            anyhow::bail!("MCP transport writer is closed");
        }

        Ok(())
    }

    /// Check if the child process is still alive and unpoisoned.
    pub async fn is_alive(&self) -> bool {
        if self.poisoned.load(Ordering::Acquire) {
            return false;
        }
        let mut child = self.child.lock().await;
        if let Some(ref mut c) = *child {
            match c.try_wait() {
                Ok(Some(_)) => false, // exited
                Ok(None) => true,     // still running
                Err(_) => false,
            }
        } else {
            false
        }
    }

    /// Shut down the transport: kill the child and its entire process group.
    pub async fn shutdown(&self) -> Result<()> {
        self.poisoned.store(true, Ordering::Release);

        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            unsafe {
                libc::killpg(pgid, libc::SIGKILL);
            }
        }

        if let Ok(mut w) = self.writer.try_lock() {
            *w = None;
        }
        if let Ok(mut r) = self.reader.try_lock() {
            *r = None;
        }

        let mut child = self.child.lock().await;
        if let Some(mut c) = child.take() {
            let _ = c.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), c.wait()).await;
        }
        Ok(())
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        self.kill_process_group_sync();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::Path;

    fn pid_alive(pid: i32) -> bool {
        unsafe { libc::kill(pid, 0) == 0 }
    }

    async fn wait_for_file(path: &Path) -> String {
        for _ in 0..100 {
            if let Ok(content) = std::fs::read_to_string(path) {
                let trimmed = content.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out waiting for {}", path.display());
    }

    #[tokio::test]
    async fn stdio_transport_cancelling_request_kills_server_and_grandchildren() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");

        // Spawn a shell simulating a hung MCP launcher (like `npx`) that spawns a
        // grandchild process and never writes a JSON-RPC reply.
        let script = format!(
            "sleep 300 & echo $! > {}; wait",
            pid_file.display()
        );
        let transport = StdioTransport::spawn(
            "/bin/sh",
            &["-c".to_string(), script],
            &HashMap::new(),
        )
        .await
        .expect("spawn stdio transport");

        let grandchild_pid: i32 = wait_for_file(&pid_file).await.parse().unwrap();
        assert!(pid_alive(grandchild_pid), "grandchild should be running");
        assert!(transport.is_alive().await);

        // Cancel an in-flight request by dropping its future after 80ms.
        let timed = tokio::time::timeout(
            Duration::from_millis(80),
            transport.request("tools/call", serde_json::json!({})),
        )
        .await;
        assert!(timed.is_err(), "request should be cancelled by outer timeout");

        // Wait briefly for OS signal delivery & reaping.
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(
            !transport.is_alive().await,
            "transport should be marked dead/poisoned after cancelled request"
        );
        assert!(
            !pid_alive(grandchild_pid),
            "grandchild pid {grandchild_pid} should be killed on request cancellation"
        );
    }

    #[tokio::test]
    async fn stdio_transport_request_timeout_kills_hung_server() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("timeout_grandchild.pid");

        let script = format!(
            "sleep 300 & echo $! > {}; wait",
            pid_file.display()
        );
        let transport = StdioTransport::spawn(
            "/bin/sh",
            &["-c".to_string(), script],
            &HashMap::new(),
        )
        .await
        .expect("spawn stdio transport");

        let grandchild_pid: i32 = wait_for_file(&pid_file).await.parse().unwrap();
        assert!(pid_alive(grandchild_pid));

        let err = transport
            .request_with_timeout(
                "tools/call",
                serde_json::json!({}),
                Duration::from_millis(120),
            )
            .await
            .expect_err("hung request should time out");
        assert!(err.to_string().contains("timed out"));

        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(!transport.is_alive().await);
        assert!(
            !pid_alive(grandchild_pid),
            "grandchild pid {grandchild_pid} should be killed on request timeout"
        );
    }
}
