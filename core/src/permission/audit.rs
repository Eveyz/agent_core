//! Non-blocking permission audit log with background batch writer and O(1) rotation.
//!
//! Hot-path `record()` enqueues onto a bounded `sync_channel` (~80ns, zero file I/O
//! or disk flush on the caller's thread). A dedicated background writer batches
//! serialization & flushes periodically (and immediately on `Deny`/`Ask`/`flush`/`Drop`).

use anyhow::{Context, Result};
use chrono::Utc;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::thread::JoinHandle;
use std::time::Duration;

use super::types::{ApprovalLevel, AuditEntry, DangerLevel, RuleSource};

const AUDIT_CHANNEL_CAPACITY: usize = 4096;
const AUDIT_BATCH_SIZE: usize = 64;
const AUDIT_FLUSH_INTERVAL: Duration = Duration::from_millis(150);

enum AuditMsg {
    Entry(AuditEntry),
    Flush(mpsc::SyncSender<()>),
    Shutdown,
}

/// Manages the permission audit log with non-blocking O(1) enqueue and O(1) rotation.
pub struct AuditLog {
    path: PathBuf,
    max_entries: usize,
    tx: Option<SyncSender<AuditMsg>>,
    worker: Option<JoinHandle<()>>,
}

impl AuditLog {
    /// Create a new audit log writing asynchronously to `path`.
    pub fn new(path: &str, max_entries: usize) -> Result<Self> {
        let path = expand_tilde(path);
        let pb = PathBuf::from(&path);
        if let Some(parent) = pb.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create audit log directory: {:?}", parent))?;
        }
        let initial_count = if pb.exists() {
            let file = File::open(&pb)
                .with_context(|| format!("failed to open existing audit log: {:?}", pb))?;
            let mut count = 0;
            for line in BufReader::new(file).lines() {
                // Skip unreadable lines instead of truncating the count at the first error.
                if let Ok(line) = line
                    && !line.trim().is_empty()
                {
                    count += 1;
                }
            }
            count
        } else {
            0
        };

        let (tx, rx) = mpsc::sync_channel::<AuditMsg>(AUDIT_CHANNEL_CAPACITY);
        let worker_path = pb.clone();
        let worker = std::thread::Builder::new()
            .name("agverse-audit-writer".to_string())
            .spawn(move || {
                audit_writer_loop(worker_path, max_entries, initial_count, rx);
            })
            .context("failed to spawn audit log writer thread")?;

        Ok(Self {
            path: pb,
            max_entries,
            tx: Some(tx),
            worker: Some(worker),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn backup_path(path: &Path) -> PathBuf {
        let mut os = path.as_os_str().to_os_string();
        os.push(".1");
        PathBuf::from(os)
    }

    /// Record a permission decision without blocking the caller on disk I/O.
    #[inline]
    pub fn record(
        &self,
        tool_name: &str,
        tool_input: &str,
        decision: &ApprovalLevel,
        source: &RuleSource,
        matched_rule: &str,
        danger_level: DangerLevel,
        reason: Option<&str>,
    ) {
        let Some(ref tx) = self.tx else {
            return;
        };
        let entry = AuditEntry {
            timestamp: Utc::now(),
            tool_name: tool_name.to_string(),
            tool_input: truncate(tool_input, 500),
            decision: *decision,
            source: *source,
            matched_rule: matched_rule.to_string(),
            danger_level,
            reason: reason.map(str::to_string),
        };
        // Non-blocking enqueue so a saturated disk can never stall tool execution.
        if let Err(mpsc::TrySendError::Full(_)) = tx.try_send(AuditMsg::Entry(entry)) {
            tracing::warn!("audit log queue full; dropping audit entry");
        }
    }

    /// Synchronously wait until all previously recorded entries have been flushed to disk.
    pub fn flush(&self) {
        if let Some(ref tx) = self.tx {
            let (ack_tx, ack_rx) = mpsc::sync_channel(1);
            if tx.send(AuditMsg::Flush(ack_tx)).is_ok() {
                let _ = ack_rx.recv_timeout(Duration::from_secs(5));
            }
        }
    }

    /// Read all retained audit entries (up to `max_entries` from `.1` + active log).
    pub fn read_all(&self) -> Result<Vec<AuditEntry>> {
        self.flush();

        let mut entries = Vec::new();
        let backup = Self::backup_path(&self.path);
        if backup.exists() {
            Self::read_entries_from(&backup, &mut entries)?;
        }
        if self.path.exists() {
            Self::read_entries_from(&self.path, &mut entries)?;
        }

        if self.max_entries > 0 && entries.len() > self.max_entries {
            let excess = entries.len() - self.max_entries;
            entries.drain(..excess);
        }
        Ok(entries)
    }

    /// Read the most recent `limit` audit entries (newest last).
    pub fn read_recent(&self, limit: usize) -> Result<Vec<AuditEntry>> {
        let mut all = self.read_all()?;
        if limit > 0 && all.len() > limit {
            let drain_end = all.len() - limit;
            all.drain(..drain_end);
        }
        Ok(all)
    }

    fn read_entries_from(path: &Path, out: &mut Vec<AuditEntry>) -> Result<()> {
        let file = File::open(path)?;
        for line in BufReader::new(file).lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(entry) = serde_json::from_str::<AuditEntry>(&line) {
                out.push(entry);
            }
        }
        Ok(())
    }

    /// Get statistics about the audit log.
    pub fn stats(&self) -> Result<AuditStats> {
        let entries = self.read_all()?;
        let total = entries.len();
        let allowed = entries
            .iter()
            .filter(|e| e.decision == ApprovalLevel::Allow)
            .count();
        let denied = entries
            .iter()
            .filter(|e| e.decision == ApprovalLevel::Deny)
            .count();
        let asked = total - allowed - denied;

        Ok(AuditStats {
            total,
            allowed,
            denied,
            asked,
        })
    }
}

impl Drop for AuditLog {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(AuditMsg::Shutdown);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct WriterHandle {
    path: PathBuf,
    max_entries: usize,
    writer: Option<BufWriter<File>>,
    entry_count: usize,
    dirty_since_flush: usize,
}

impl WriterHandle {
    fn write_entry(&mut self, entry: &AuditEntry) {
        let line = match serde_json::to_string(entry) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!(error = %e, "failed to serialize audit entry");
                return;
            }
        };

        if self.max_entries > 0 && self.entry_count >= self.max_entries {
            if let Some(mut w) = self.writer.take() {
                let _ = w.flush();
            }
            if self.path.exists() {
                let backup = AuditLog::backup_path(&self.path);
                if let Err(e) = std::fs::rename(&self.path, &backup) {
                    tracing::error!(error = %e, "failed to rotate audit log");
                }
            }
            self.entry_count = 0;
            self.dirty_since_flush = 0;
        }

        if self.writer.is_none() {
            match std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
            {
                Ok(file) => self.writer = Some(BufWriter::with_capacity(16 * 1024, file)),
                Err(e) => {
                    tracing::error!(error = %e, "failed to open audit log");
                    return;
                }
            }
        }

        if let Some(ref mut w) = self.writer {
            if let Err(e) = writeln!(w, "{line}") {
                tracing::error!(error = %e, "failed to write audit entry");
                return;
            }
            self.entry_count += 1;
            self.dirty_since_flush += 1;
            // Flush immediately on high-signal decisions (Deny/Ask) or full batch.
            if self.dirty_since_flush >= AUDIT_BATCH_SIZE
                || matches!(entry.decision, ApprovalLevel::Deny | ApprovalLevel::Ask)
            {
                let _ = w.flush();
                self.dirty_since_flush = 0;
            }
        }
    }

    fn flush(&mut self) {
        if self.dirty_since_flush > 0
            && let Some(ref mut w) = self.writer
        {
            let _ = w.flush();
            self.dirty_since_flush = 0;
        }
    }
}

fn audit_writer_loop(
    path: PathBuf,
    max_entries: usize,
    initial_count: usize,
    rx: mpsc::Receiver<AuditMsg>,
) {
    let mut handle = WriterHandle {
        path,
        max_entries,
        writer: None,
        entry_count: initial_count,
        dirty_since_flush: 0,
    };

    loop {
        let msg = if handle.dirty_since_flush > 0 {
            match rx.recv_timeout(AUDIT_FLUSH_INTERVAL) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => {
                    handle.flush();
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(m) => m,
                Err(_) => break,
            }
        };

        match msg {
            AuditMsg::Entry(entry) => handle.write_entry(&entry),
            AuditMsg::Flush(ack) => {
                handle.flush();
                let _ = ack.send(());
            }
            AuditMsg::Shutdown => {
                // Drain any remaining queued entries before exiting.
                while let Ok(AuditMsg::Entry(entry)) = rx.try_recv() {
                    handle.write_entry(&entry);
                }
                handle.flush();
                break;
            }
        }
    }
    handle.flush();
}

/// Summary statistics for the audit log.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AuditStats {
    pub total: usize,
    pub allowed: usize,
    pub denied: usize,
    pub asked: usize,
}

fn truncate(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        s.to_string()
    } else {
        let safe_end = crate::util::floor_char_boundary(s, max_len);
        format!("{}...<truncated>", &s[..safe_end])
    }
}

fn expand_tilde(path: &str) -> String {
    crate::util::expand_tilde(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_record_and_read() {
        let dir = TempDir::new().unwrap();
        let log_path = dir.path().join("audit.jsonl");
        let log = AuditLog::new(log_path.to_str().unwrap(), 100).unwrap();

        log.record(
            "read_file",
            r#"{"path": "/tmp/test.txt"}"#,
            &ApprovalLevel::Allow,
            &RuleSource::Builtin,
            "builtin: read_file → Allow",
            DangerLevel::ReadOnly,
            None,
        );

        log.record(
            "shell",
            r#"{"command": "rm -rf /"}"#,
            &ApprovalLevel::Deny,
            &RuleSource::Builtin,
            "builtin: shell + rm → Deny",
            DangerLevel::Destructive,
            Some("Destructive command blocked"),
        );

        let entries = log.read_all().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].decision, ApprovalLevel::Allow);
        assert_eq!(entries[1].decision, ApprovalLevel::Deny);
    }

    #[test]
    fn test_stats() {
        let dir = TempDir::new().unwrap();
        let log_path = dir.path().join("audit.jsonl");
        let log = AuditLog::new(log_path.to_str().unwrap(), 100).unwrap();

        log.record(
            "read_file",
            "{}",
            &ApprovalLevel::Allow,
            &RuleSource::Builtin,
            "",
            DangerLevel::ReadOnly,
            None,
        );
        log.record(
            "shell",
            "{}",
            &ApprovalLevel::Deny,
            &RuleSource::Builtin,
            "",
            DangerLevel::System,
            None,
        );
        log.record(
            "write_file",
            "{}",
            &ApprovalLevel::Ask,
            &RuleSource::Builtin,
            "",
            DangerLevel::ReadWrite,
            None,
        );

        let stats = log.stats().unwrap();
        assert_eq!(stats.total, 3);
        assert_eq!(stats.allowed, 1);
        assert_eq!(stats.denied, 1);
        assert_eq!(stats.asked, 1);
    }

    #[test]
    fn test_o1_rotation_preserves_latest_max_entries_across_rollovers() {
        let dir = TempDir::new().unwrap();
        let log_path = dir.path().join("audit.jsonl");
        let backup_path = dir.path().join("audit.jsonl.1");
        let log = AuditLog::new(log_path.to_str().unwrap(), 5).unwrap();

        for i in 0..7 {
            log.record(
                "shell",
                &format!(r#"{{"i":{i}}}"#),
                &ApprovalLevel::Allow,
                &RuleSource::Builtin,
                "",
                DangerLevel::ReadOnly,
                None,
            );
        }
        log.flush();

        assert!(backup_path.exists());
        assert_eq!(
            std::fs::read_to_string(&backup_path)
                .unwrap()
                .lines()
                .count(),
            5
        );
        assert_eq!(
            std::fs::read_to_string(&log_path).unwrap().lines().count(),
            2
        );

        let entries = log.read_all().unwrap();
        assert_eq!(entries.len(), 5);
        let inputs: Vec<&str> = entries.iter().map(|e| e.tool_input.as_str()).collect();
        assert_eq!(
            inputs,
            vec![
                r#"{"i":2}"#,
                r#"{"i":3}"#,
                r#"{"i":4}"#,
                r#"{"i":5}"#,
                r#"{"i":6}"#,
            ]
        );

        for i in 7..12 {
            log.record(
                "shell",
                &format!(r#"{{"i":{i}}}"#),
                &ApprovalLevel::Allow,
                &RuleSource::Builtin,
                "",
                DangerLevel::ReadOnly,
                None,
            );
        }
        let entries = log.read_all().unwrap();
        assert_eq!(entries.len(), 5);
        let inputs: Vec<&str> = entries.iter().map(|e| e.tool_input.as_str()).collect();
        assert_eq!(
            inputs,
            vec![
                r#"{"i":7}"#,
                r#"{"i":8}"#,
                r#"{"i":9}"#,
                r#"{"i":10}"#,
                r#"{"i":11}"#,
            ]
        );

        drop(log);
        let reopened = AuditLog::new(log_path.to_str().unwrap(), 5).unwrap();
        for i in 12..15 {
            reopened.record(
                "shell",
                &format!(r#"{{"i":{i}}}"#),
                &ApprovalLevel::Allow,
                &RuleSource::Builtin,
                "",
                DangerLevel::ReadOnly,
                None,
            );
        }
        reopened.flush();
        assert_eq!(
            std::fs::read_to_string(&log_path).unwrap().lines().count(),
            5
        );
        reopened.record(
            "shell",
            r#"{"i":15}"#,
            &ApprovalLevel::Allow,
            &RuleSource::Builtin,
            "",
            DangerLevel::ReadOnly,
            None,
        );
        reopened.flush();
        assert_eq!(
            std::fs::read_to_string(&log_path).unwrap().lines().count(),
            1
        );
        let entries = reopened.read_all().unwrap();
        let inputs: Vec<&str> = entries.iter().map(|e| e.tool_input.as_str()).collect();
        assert_eq!(
            inputs,
            vec![
                r#"{"i":11}"#,
                r#"{"i":12}"#,
                r#"{"i":13}"#,
                r#"{"i":14}"#,
                r#"{"i":15}"#,
            ]
        );
    }
}
