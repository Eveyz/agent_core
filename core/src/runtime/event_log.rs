//! EventLog — append-only JSONL persistence for Run events.
//!
//! Each Run writes its events to `~/.agverse/runs/{run_id}.jsonl`.
//! This enables:
//! - **Replay**: re-execute or visualize a past Run's event sequence
//! - **Fork**: start a new Run from a past Run's context at a specific event
//! - **Audit**: full trace of what happened, for debugging and trust
//! - **Reflector**: the offline reflection framework can analyze traces
//!
//! Publication happens only after the envelope has been appended and flushed.

use anyhow::{Context, Result};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;

use crate::runtime::event::{Envelope, RunEvent, RunId};

/// Append-only event log for a single Run.
pub struct EventLog {
    run_id: RunId,
    path: PathBuf,
    /// Persistent buffered writer, opened lazily on first append and reopened after rotation.
    writer: Option<BufWriter<File>>,
    /// Number of events appended through this log instance.
    entry_count: usize,
    /// Whether writes are enabled (false if the directory couldn't be created).
    writable: bool,
    /// Maximum file size in bytes before rotation (default: 100 MB).
    max_file_size: u64,
    /// Maximum number of rotated backup files to keep (default: 5).
    max_files: usize,
    /// Bytes written to the active file (initialized once on open from file metadata).
    bytes_written: u64,
}

impl EventLog {
    /// Create a new EventLog for a Run, creating its parent directory if needed.
    /// The JSONL file itself is opened lazily on the first append.
    pub fn new(run_id: &str, base_dir: &str) -> Self {
        let dir = PathBuf::from(base_dir);
        let path = dir.join(format!("{run_id}.jsonl"));

        // Ensure directory exists
        let writable = std::fs::create_dir_all(&dir).is_ok();

        Self {
            run_id: run_id.to_string(),
            path,
            writer: None,
            entry_count: 0,
            writable,
            max_file_size: 100 * 1024 * 1024, // 100 MB
            max_files: 5,
            bytes_written: 0,
        }
    }

    /// Configure rotation limits for this log.
    pub fn with_rotation(mut self, max_file_size: u64, max_files: usize) -> Self {
        self.max_file_size = max_file_size;
        self.max_files = max_files;
        self
    }

    /// Returns true for high-frequency streaming deltas that can stay buffered
    /// in `BufWriter` until the buffer fills or a lifecycle/terminal event flushes it.
    pub fn is_transient_stream_event(event: &RunEvent) -> bool {
        matches!(
            event,
            RunEvent::ModelStreaming { .. }
                | RunEvent::MessageUpdate { .. }
                | RunEvent::ToolUpdate { .. }
                | RunEvent::ToolPreparing { .. }
        )
    }

    fn ensure_writer(&mut self) -> Result<()> {
        if self.writer.is_some() {
            return Ok(());
        }
        let file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&self.path)
            .with_context(|| format!("failed to open event log: {}", self.path.display()))?;
        self.bytes_written = file.metadata().map(|m| m.len()).unwrap_or(0);
        self.writer = Some(BufWriter::new(file));
        Ok(())
    }

    /// Rotate log files when the current file reaches the size limit.
    /// Renames: .jsonl → .jsonl.1, .1 → .2, ..., oldest is removed.
    fn rotate_if_needed(&mut self) {
        if !self.writable || self.max_file_size == 0 || self.bytes_written < self.max_file_size {
            return;
        }

        tracing::info!(
            path = %self.path.display(),
            size = self.bytes_written,
            "rotating event log"
        );

        // Flush and close the active writer before renaming the file on disk.
        if let Some(mut writer) = self.writer.take() {
            let _ = writer.flush();
        }

        if self.max_files == 0 {
            let _ = std::fs::remove_file(&self.path);
        } else {
            // Shift rotated files: .jsonl.N-1 → .jsonl.N
            for i in (1..self.max_files).rev() {
                let from = self.path.with_extension(format!("jsonl.{i}"));
                let to = self.path.with_extension(format!("jsonl.{}", i + 1));
                if from.exists() {
                    let _ = std::fs::rename(&from, &to);
                }
            }

            // Rename current file: .jsonl → .jsonl.1
            let backup = self.path.with_extension("jsonl.1");
            if self.path.exists() {
                let _ = std::fs::rename(&self.path, &backup);
            }
        }

        // Reset write tracking — a new empty file will be created on next append.
        self.bytes_written = 0;
    }

    /// Append an envelope, flushing the persistent writer only when `flush` is true.
    pub fn append_with_flush(&mut self, env: Envelope, flush: bool) -> Result<()> {
        if !self.writable {
            anyhow::bail!(
                "event log directory is not writable: {}",
                self.path.display()
            );
        }

        self.ensure_writer()?;
        self.rotate_if_needed();
        self.ensure_writer()?;

        let line = serde_json::to_string(&env)?;
        let writer = self
            .writer
            .as_mut()
            .expect("writer initialized by ensure_writer");
        writeln!(writer, "{line}")?;
        if flush {
            writer.flush()?;
        }
        self.bytes_written += line.len() as u64 + 1;
        self.entry_count += 1;
        Ok(())
    }

    /// Append an envelope. High-frequency streaming events are buffered in the
    /// persistent `BufWriter` and flushed on lifecycle/terminal events (or Drop).
    pub fn append(&mut self, env: Envelope) -> Result<()> {
        let flush = !Self::is_transient_stream_event(&env.event);
        self.append_with_flush(env, flush)
    }

    /// Flush any buffered events to disk.
    pub fn flush(&mut self) -> Result<()> {
        if let Some(ref mut writer) = self.writer {
            writer.flush()?;
        }
        Ok(())
    }

    /// Number of events appended to this log instance.
    pub fn len(&self) -> usize {
        self.entry_count
    }

    /// Whether no events have been appended to this log instance.
    pub fn is_empty(&self) -> bool {
        self.entry_count == 0
    }

    /// The run ID this log belongs to.
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// The file path of the JSONL log.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Load a trace from a JSONL file (for replay).
    pub fn load(path: &std::path::Path) -> Result<Vec<Envelope>> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read event log: {path:?}"))?;

        let mut events = Vec::new();
        for (i, line) in content.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let env: Envelope = serde_json::from_str(line)
                .with_context(|| format!("failed to parse event log line {}: {line}", i + 1))?;
            events.push(env);
        }
        validate_and_sort(events)
    }

    /// Load envelopes with `seq > from_seq` from a JSONL log (for resync).
    ///
    /// Used by the frontend to recover events lost to broadcast lag (B2).
    pub fn replay_since(path: &std::path::Path, from_seq: u64) -> Result<Vec<Envelope>> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read event log: {path:?}"))?;

        let mut events = Vec::new();
        for (i, line) in content.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Envelope>(line) {
                Ok(env) if env.seq > from_seq => events.push(env),
                Ok(_) => {}
                Err(error) => anyhow::bail!("invalid event log line {}: {error}", i + 1),
            }
        }
        validate_and_sort(events)
    }

    /// List all Run IDs that have event logs in the given directory.
    pub fn list_runs(base_dir: &str) -> Result<Vec<RunId>> {
        let dir = PathBuf::from(base_dir);
        if !dir.exists() {
            return Ok(Vec::new());
        }

        let mut run_ids = Vec::new();
        for entry in
            std::fs::read_dir(&dir).with_context(|| format!("failed to read runs dir: {dir:?}"))?
        {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    run_ids.push(stem.to_string());
                }
            }
        }
        run_ids.sort();
        Ok(run_ids)
    }
}

impl Drop for EventLog {
    fn drop(&mut self) {
        if let Some(ref mut writer) = self.writer {
            let _ = writer.flush();
        }
    }
}

fn validate_and_sort(mut events: Vec<Envelope>) -> Result<Vec<Envelope>> {
    events.sort_by_key(|event| event.seq);
    let mut deduped = Vec::with_capacity(events.len());
    for event in events {
        if let Some(previous) = deduped.last() {
            let previous: &Envelope = previous;
            if previous.seq == event.seq {
                if previous.event_id != event.event_id {
                    anyhow::bail!(
                        "conflicting events at sequence {}: {} != {}",
                        event.seq,
                        previous.event_id,
                        event.event_id
                    );
                }
                continue;
            }
        }
        deduped.push(event);
    }
    Ok(deduped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::event::{Envelope, RunEvent};
    use crate::runtime::state::RunState;
    use tempfile::TempDir;

    #[test]
    fn append_writes_to_file() {
        let dir = TempDir::new().unwrap();
        let mut log = EventLog::new("run-1", dir.path().to_str().unwrap());

        log.append(Envelope {
            seq: 0,
            event_id: "e0".into(),
            run_id: "run-1".into(),
            session_id: None,
            turn_id: None,
            parent_call_id: None,
            ts: chrono::Utc::now(),
            event: RunEvent::RunCreated {
                id: "run-1".into(),
                session_id: None,
                prompt_id: None,
            },
        })
        .unwrap();
        log.append(Envelope {
            seq: 1,
            event_id: "e1".into(),
            run_id: "run-1".into(),
            session_id: None,
            turn_id: None,
            parent_call_id: None,
            ts: chrono::Utc::now(),
            event: RunEvent::RunStarted,
        })
        .unwrap();

        assert_eq!(log.len(), 2);

        // File should exist and contain 2 lines
        let content = std::fs::read_to_string(log.path()).unwrap();
        assert_eq!(content.lines().count(), 2);
    }

    #[test]
    fn load_reads_back_events() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("run-2.jsonl");

        // Write some events
        {
            let mut log = EventLog::new("run-2", dir.path().to_str().unwrap());
            log.append(Envelope {
                seq: 0,
                event_id: "e0".into(),
                run_id: "run-2".into(),
                session_id: None,
                turn_id: None,
                parent_call_id: None,
                ts: chrono::Utc::now(),
                event: RunEvent::RunCreated {
                    id: "run-2".into(),
                    session_id: None,
                    prompt_id: None,
                },
            })
            .unwrap();
            log.append(Envelope {
                seq: 1,
                event_id: "e1".into(),
                run_id: "run-2".into(),
                session_id: None,
                turn_id: None,
                parent_call_id: None,
                ts: chrono::Utc::now(),
                event: RunEvent::StateChanged {
                    from: RunState::Created,
                    to: RunState::Running,
                },
            })
            .unwrap();
            log.append(Envelope {
                seq: 2,
                event_id: "e2".into(),
                run_id: "run-2".into(),
                session_id: None,
                turn_id: None,
                parent_call_id: None,
                ts: chrono::Utc::now(),
                event: RunEvent::RunCompleted {
                    final_text: "done".into(),
                },
            })
            .unwrap();
        }

        // Load them back
        let events = EventLog::load(&path).unwrap();
        assert_eq!(events.len(), 3);
        assert!(matches!(events[0].event, RunEvent::RunCreated { .. }));
        assert!(matches!(events[2].event, RunEvent::RunCompleted { .. }));
    }

    #[test]
    fn list_runs_finds_jsonl_files() {
        let dir = TempDir::new().unwrap();

        {
            let mut log1 = EventLog::new("run-a", dir.path().to_str().unwrap());
            log1.append(Envelope {
                seq: 0,
                event_id: "e0".into(),
                run_id: "run-a".into(),
                session_id: None,
                turn_id: None,
                parent_call_id: None,
                ts: chrono::Utc::now(),
                event: RunEvent::RunStarted,
            })
            .unwrap();
            let mut log2 = EventLog::new("run-b", dir.path().to_str().unwrap());
            log2.append(Envelope {
                seq: 0,
                event_id: "e0".into(),
                run_id: "run-b".into(),
                session_id: None,
                turn_id: None,
                parent_call_id: None,
                ts: chrono::Utc::now(),
                event: RunEvent::RunStarted,
            })
            .unwrap();
        }

        let runs = EventLog::list_runs(dir.path().to_str().unwrap()).unwrap();
        assert_eq!(runs.len(), 2);
        assert!(runs.contains(&"run-a".to_string()));
        assert!(runs.contains(&"run-b".to_string()));
    }

    #[test]
    fn list_runs_empty_dir() {
        let dir = TempDir::new().unwrap();
        let runs = EventLog::list_runs(dir.path().to_str().unwrap()).unwrap();
        assert!(runs.is_empty());
    }

    #[test]
    fn list_runs_nonexistent_dir() {
        let runs = EventLog::list_runs("/nonexistent/path/that/does/not/exist").unwrap();
        assert!(runs.is_empty());
    }

    #[test]
    fn replay_sorts_and_rejects_conflicting_duplicate_sequences() {
        let event = |seq, event_id: &str| Envelope {
            seq,
            event_id: event_id.into(),
            run_id: "run-conflict".into(),
            session_id: None,
            turn_id: None,
            parent_call_id: None,
            ts: chrono::Utc::now(),
            event: RunEvent::RunStarted,
        };
        let sorted = validate_and_sort(vec![event(2, "e2"), event(1, "e1")]).unwrap();
        assert_eq!(
            sorted.iter().map(|event| event.seq).collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert!(validate_and_sort(vec![event(1, "e1"), event(1, "different")]).is_err());
    }

    #[test]
    fn persistent_writer_rotates_and_replays_cleanly() {
        let dir = TempDir::new().unwrap();
        let make_env = |seq: u64, text: &str| Envelope {
            seq,
            event_id: format!("e{seq}"),
            run_id: "run-rot".into(),
            session_id: None,
            turn_id: None,
            parent_call_id: None,
            ts: chrono::Utc::now(),
            event: RunEvent::RunCompleted {
                final_text: text.to_string(),
            },
        };

        let mut log = EventLog::new("run-rot", dir.path().to_str().unwrap()).with_rotation(300, 2);
        let payload = "x".repeat(180);
        // Each line is > 250 bytes, so every append after the first rotates.
        log.append(make_env(0, &payload)).unwrap();
        log.append(make_env(1, &payload)).unwrap();
        log.append(make_env(2, &payload)).unwrap();
        assert_eq!(log.len(), 3);
        assert!(!log.is_empty());

        let p0 = dir.path().join("run-rot.jsonl");
        let p1 = dir.path().join("run-rot.jsonl.1");
        let p2 = dir.path().join("run-rot.jsonl.2");
        assert!(p0.exists());
        assert!(p1.exists());
        assert!(p2.exists());

        let active_events = EventLog::load(&p0).unwrap();
        assert_eq!(active_events.len(), 1);
        assert_eq!(active_events[0].seq, 2);

        let replayed_backup = EventLog::replay_since(&p1, 0).unwrap();
        assert_eq!(replayed_backup.len(), 1);
        assert_eq!(replayed_backup[0].seq, 1);
    }

    #[test]
    fn transient_events_buffer_until_lifecycle_flush_or_explicit_flush() {
        let dir = TempDir::new().unwrap();
        let mut log = EventLog::new("run-buf", dir.path().to_str().unwrap());

        log.append(Envelope {
            seq: 0,
            event_id: "e0".into(),
            run_id: "run-buf".into(),
            session_id: None,
            turn_id: None,
            parent_call_id: None,
            ts: chrono::Utc::now(),
            event: RunEvent::ModelStreaming {
                subagent_id: None,
                message_id: "m1".into(),
                delta: crate::types::MessageDelta::Text("hello".into()),
            },
        })
        .unwrap();
        // Buffered in BufWriter (not flushed to disk yet).
        assert_eq!(log.len(), 1);
        let before_flush = std::fs::read_to_string(log.path()).unwrap();
        assert!(before_flush.is_empty());

        // Lifecycle event flushes both the buffered delta and itself.
        log.append(Envelope {
            seq: 1,
            event_id: "e1".into(),
            run_id: "run-buf".into(),
            session_id: None,
            turn_id: None,
            parent_call_id: None,
            ts: chrono::Utc::now(),
            event: RunEvent::RunCompleted {
                final_text: "hello".into(),
            },
        })
        .unwrap();
        assert_eq!(log.len(), 2);

        let loaded = EventLog::load(log.path()).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].seq, 0);
        assert_eq!(loaded[1].seq, 1);

        let replayed = EventLog::replay_since(log.path(), 0).unwrap();
        assert_eq!(replayed.len(), 1);
        assert_eq!(replayed[0].seq, 1);
    }

    #[test]
    fn reopen_existing_log_initializes_bytes_written_for_rotation() {
        let dir = TempDir::new().unwrap();
        let make_env = |seq: u64, text: &str| Envelope {
            seq,
            event_id: format!("e{seq}"),
            run_id: "run-reopen".into(),
            session_id: None,
            turn_id: None,
            parent_call_id: None,
            ts: chrono::Utc::now(),
            event: RunEvent::RunCompleted {
                final_text: text.to_string(),
            },
        };

        {
            let mut log = EventLog::new("run-reopen", dir.path().to_str().unwrap());
            log.append(make_env(0, &"a".repeat(250))).unwrap();
        }

        // Reopen with a small rotation cap — first append should see existing bytes >= 200 and rotate.
        let mut log =
            EventLog::new("run-reopen", dir.path().to_str().unwrap()).with_rotation(200, 2);
        log.append(make_env(1, "second")).unwrap();

        let p1 = dir.path().join("run-reopen.jsonl.1");
        assert!(p1.exists());
        assert_eq!(EventLog::load(&p1).unwrap()[0].seq, 0);
        assert_eq!(EventLog::load(log.path()).unwrap()[0].seq, 1);
    }
}
