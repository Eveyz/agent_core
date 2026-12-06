//! Audit log — records every permission decision for later review.
//!
//! Format: JSONL (one JSON object per line), append-only.
//! Configurable max entries; oldest entries are trimmed when limit is reached.

use anyhow::{Context, Result};
use chrono::Utc;
use parking_lot::Mutex;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use super::types::{ApprovalLevel, AuditEntry, DangerLevel, RuleSource};

struct AuditState {
    writer: Option<BufWriter<File>>,
    entry_count: usize,
}

/// Manages the permission audit log with O(1) append and O(1) rotation.
pub struct AuditLog {
    path: PathBuf,
    max_entries: usize,
    state: Mutex<AuditState>,
}

impl AuditLog {
    /// Create a new audit log that writes to the given file path.
    /// Creates parent directories if needed and initializes line count once
    /// if the log file already exists.
    pub fn new(path: &str, max_entries: usize) -> Result<Self> {
        let path = expand_tilde(path);
        let pb = PathBuf::from(&path);
        if let Some(parent) = pb.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create audit log directory: {:?}", parent))?;
        }
        let entry_count = if pb.exists() {
            let file = File::open(&pb)
                .with_context(|| format!("failed to open existing audit log: {:?}", pb))?;
            BufReader::new(file)
                .lines()
                .filter_map(|l| l.ok())
                .filter(|l| !l.trim().is_empty())
                .count()
        } else {
            0
        };
        Ok(Self {
            path: pb,
            max_entries,
            state: Mutex::new(AuditState {
                writer: None,
                entry_count,
            }),
        })
    }

    fn backup_path(path: &Path) -> PathBuf {
        let mut os = path.as_os_str().to_os_string();
        os.push(".1");
        PathBuf::from(os)
    }

    /// Record a permission decision.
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
        let entry = AuditEntry {
            timestamp: Utc::now(),
            tool_name: tool_name.to_string(),
            tool_input: truncate(tool_input, 500),
            decision: decision.clone(),
            source: source.clone(),
            matched_rule: matched_rule.to_string(),
            danger_level,
            reason: reason.map(|s| s.to_string()),
        };

        let line = match serde_json::to_string(&entry) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!(error = %e, "failed to serialize audit entry");
                return;
            }
        };

        if let Err(e) = self.append_line(&line) {
            tracing::error!(error = %e, "failed to write audit entry");
        }
    }

    /// Read all retained audit entries (up to `max_entries` from `.1` + active log).
    pub fn read_all(&self) -> Result<Vec<AuditEntry>> {
        let mut state = self.state.lock();
        if let Some(ref mut writer) = state.writer {
            let _ = writer.flush();
        }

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

    fn append_line(&self, line: &str) -> Result<()> {
        let mut state = self.state.lock();

        if self.max_entries > 0 && state.entry_count >= self.max_entries {
            if let Some(mut writer) = state.writer.take() {
                let _ = writer.flush();
            }
            if self.path.exists() {
                let backup = Self::backup_path(&self.path);
                std::fs::rename(&self.path, &backup)
                    .with_context(|| format!("failed to rotate audit log: {:?}", self.path))?;
            }
            state.entry_count = 0;
        }

        if state.writer.is_none() {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .with_context(|| format!("failed to open audit log: {:?}", self.path))?;
            state.writer = Some(BufWriter::new(file));
        }

        let writer = state.writer.as_mut().expect("writer initialized above");
        writeln!(writer, "{line}")?;
        writer.flush()?;
        state.entry_count += 1;
        Ok(())
    }
}

impl Drop for AuditLog {
    fn drop(&mut self) {
        if let Some(ref mut writer) = self.state.get_mut().writer {
            let _ = writer.flush();
        }
    }
}

/// Summary statistics for the audit log.
#[derive(Debug, Clone)]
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

        // Second rollover overwrites `.1` cleanly.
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

        // Reopening existing log picks up current entry count (2) and rotates at 5.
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
        // Still 5 entries in active file; hasn't rotated a third time yet.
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
