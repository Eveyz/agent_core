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
use serde::Deserialize;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::runtime::event::{Envelope, RunEvent, RunId};

/// Default retention cap for `~/.agverse/runs`: keep up to 150 newest run logs.
pub const DEFAULT_MAX_RUN_LOG_FILES: usize = 150;
/// Default aggregate size cap for `~/.agverse/runs`: 50 MB.
pub const DEFAULT_MAX_RUN_LOG_TOTAL_BYTES: u64 = 50 * 1024 * 1024;
const EVENT_LOG_BUF_CAPACITY: usize = 64 * 1024;
const LINE_BUF_SHRINK_THRESHOLD: usize = 64 * 1024;
const LINE_BUF_TARGET_CAPACITY: usize = 16 * 1024;

/// Append-only event log for a single Run.
pub struct EventLog {
    run_id: RunId,
    path: PathBuf,
    /// Persistent buffered writer, opened lazily on first append and reopened after rotation.
    writer: Option<BufWriter<File>>,
    /// Reusable serialization buffer to eliminate per-event String heap allocations.
    line_buf: Vec<u8>,
    /// Number of events appended through this log instance.
    entry_count: usize,
    /// Whether writes are enabled (false if the directory couldn't be created).
    writable: bool,
    /// Maximum file size in bytes before rotation (default: 20 MB).
    max_file_size: u64,
    /// Maximum number of rotated backup files to keep (default: 2).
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
            line_buf: Vec::with_capacity(512),
            entry_count: 0,
            writable,
            max_file_size: 20 * 1024 * 1024, // 20 MB
            max_files: 2,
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
        self.writer = Some(BufWriter::with_capacity(EVENT_LOG_BUF_CAPACITY, file));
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

    /// Internal helper: serialize `env` into `self.line_buf` (ending with `\n`)
    /// and write it to the persistent `BufWriter`. Returns the JSON byte length
    /// excluding the trailing newline.
    fn write_envelope_into_buf(&mut self, env: &Envelope, flush: bool) -> Result<usize> {
        if !self.writable {
            anyhow::bail!(
                "event log directory is not writable: {}",
                self.path.display()
            );
        }

        self.ensure_writer()?;
        self.rotate_if_needed();
        self.ensure_writer()?;

        self.line_buf.clear();
        serde_json::to_writer(&mut self.line_buf, env)?;
        let json_len = self.line_buf.len();
        self.line_buf.push(b'\n');
        let written = self.line_buf.len() as u64;

        let writer = self
            .writer
            .as_mut()
            .expect("writer initialized by ensure_writer");
        writer.write_all(&self.line_buf)?;
        if flush {
            writer.flush()?;
        }
        self.bytes_written += written;
        self.entry_count += 1;
        Ok(json_len)
    }

    fn maybe_shrink_line_buf(&mut self) {
        if self.line_buf.capacity() > LINE_BUF_SHRINK_THRESHOLD {
            self.line_buf.clear();
            self.line_buf.shrink_to(LINE_BUF_TARGET_CAPACITY);
        }
    }

    /// Append an envelope, flushing the persistent writer only when `flush` is true.
    pub fn append_with_flush(&mut self, env: Envelope, flush: bool) -> Result<()> {
        self.write_envelope_into_buf(&env, flush)?;
        self.maybe_shrink_line_buf();
        Ok(())
    }

    /// Append an envelope by reference and return its serialized JSON line
    /// (without trailing `\n`) so callers can populate an in-memory resync
    /// ring buffer without serializing the envelope twice.
    pub fn append_returning_json(&mut self, env: &Envelope, flush: bool) -> Result<String> {
        let json_len = self.write_envelope_into_buf(env, flush)?;
        let json_line = std::str::from_utf8(&self.line_buf[..json_len])
            .context("serialized envelope was not valid UTF-8")?
            .to_owned();
        self.maybe_shrink_line_buf();
        Ok(json_line)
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

    /// Load a trace from a JSONL file (for replay), streaming line-by-line
    /// so memory usage stays proportional to parsed events rather than holding
    /// the entire raw file string in RAM.
    ///
    /// Tolerates a crash-truncated trailing line at EOF (no trailing `\n`),
    /// while still failing on mid-file corruption.
    pub fn load(path: &Path) -> Result<Vec<Envelope>> {
        let file =
            File::open(path).with_context(|| format!("failed to read event log: {path:?}"))?;
        let mut reader = BufReader::with_capacity(EVENT_LOG_BUF_CAPACITY, file);
        let mut events = Vec::new();
        let mut line = String::new();
        let mut line_no = 0usize;
        loop {
            line.clear();
            let bytes = reader
                .read_line(&mut line)
                .with_context(|| format!("failed to read event log: {path:?}"))?;
            if bytes == 0 {
                break;
            }
            line_no += 1;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<Envelope>(trimmed) {
                Ok(env) => events.push(env),
                Err(err) => {
                    if !line.ends_with('\n') && reader.fill_buf()?.is_empty() {
                        tracing::warn!(
                            path = %path.display(),
                            line = line_no,
                            error = %err,
                            "ignoring crash-truncated trailing line in event log"
                        );
                        break;
                    }
                    return Err(err).with_context(|| {
                        format!("failed to parse event log line {line_no}: {trimmed}")
                    });
                }
            }
        }
        validate_and_sort(events)
    }

    /// Prune oldest `.jsonl` (and rotated `.jsonl.<N>`) run logs in `base_dir`
    /// whenever file count exceeds `max_files` or total disk usage exceeds
    /// `max_total_bytes`. Returns the number of deleted files.
    pub fn prune_old_logs(base_dir: &Path, max_files: usize, max_total_bytes: u64) -> usize {
        let Ok(entries) = std::fs::read_dir(base_dir) else {
            return 0;
        };
        let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let name = match path.file_name().and_then(|n| n.to_str()) {
                Some(n) => n,
                None => continue,
            };
            let is_run_log = name.ends_with(".jsonl") || name.contains(".jsonl.");
            if !is_run_log {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            files.push((modified, meta.len(), path));
        }

        // Sort newest-first so we always retain the most recent run traces.
        files.sort_by(|a, b| b.0.cmp(&a.0));

        let mut kept_files = 0usize;
        let mut kept_bytes = 0u64;
        let mut removed = 0usize;
        for (_, size, path) in files {
            let within_file_cap = kept_files < max_files;
            let within_byte_cap =
                kept_files == 0 || kept_bytes.saturating_add(size) <= max_total_bytes;
            if within_file_cap && within_byte_cap {
                kept_files += 1;
                kept_bytes = kept_bytes.saturating_add(size);
            } else if std::fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        removed
    }

    /// Prune oldest files matching `suffixes` inside `base_dir` (including
    /// 1-level subdirectories such as per-workspace subagent transcript dirs)
    /// whenever count exceeds `max_files` or bytes exceed `max_total_bytes`.
    pub fn prune_old_files_by_suffix(
        base_dir: &Path,
        suffixes: &[&str],
        max_files: usize,
        max_total_bytes: u64,
    ) -> usize {
        let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
        let mut dirs_to_scan = vec![base_dir.to_path_buf()];
        if let Ok(entries) = std::fs::read_dir(base_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    dirs_to_scan.push(p);
                }
            }
        }
        for dir in dirs_to_scan {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !suffixes.iter().any(|s| name.ends_with(s)) {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                files.push((modified, meta.len(), path));
            }
        }

        files.sort_by(|a, b| b.0.cmp(&a.0));
        let mut kept_files = 0usize;
        let mut kept_bytes = 0u64;
        let mut removed = 0usize;
        for (_, size, path) in files {
            let within_file_cap = kept_files < max_files;
            let within_byte_cap =
                kept_files == 0 || kept_bytes.saturating_add(size) <= max_total_bytes;
            if within_file_cap && within_byte_cap {
                kept_files += 1;
                kept_bytes = kept_bytes.saturating_add(size);
            } else if std::fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        removed
    }

    /// Collect candidate log files in chronological order (oldest rotated backup
    /// first, active `.jsonl` last). When `path` is already a rotated backup
    /// (e.g., `.jsonl.1`), only that single file is scanned.
    fn collect_replay_paths(path: &Path) -> Vec<(PathBuf, bool)> {
        let mut paths = Vec::new();
        if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            let mut backups = Vec::new();
            for i in 1..=8usize {
                let candidate = path.with_extension(format!("jsonl.{i}"));
                if candidate.exists() {
                    backups.push((candidate, true));
                } else {
                    break;
                }
            }
            backups.reverse();
            paths.extend(backups);
        }
        paths.push((path.to_path_buf(), false));
        paths
    }

    /// Load envelopes with `seq > from_seq` from a JSONL log (for resync).
    ///
    /// Streams line-by-line across rotated backups (`.jsonl.2` -> `.jsonl.1` ->
    /// `.jsonl`), fast-skips `seq <= from_seq` without deserializing payloads,
    /// and tolerates a crash-truncated trailing EOF line.
    pub fn replay_since(path: &std::path::Path, from_seq: u64) -> Result<Vec<Envelope>> {
        let mut events = Vec::new();
        let mut line = String::new();

        for (file_path, is_backup) in Self::collect_replay_paths(path) {
            let file = match File::open(&file_path) {
                Ok(f) => f,
                Err(err) if is_backup && err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("failed to read event log: {file_path:?}"));
                }
            };
            let mut reader = BufReader::with_capacity(EVENT_LOG_BUF_CAPACITY, file);
            let mut line_no = 0usize;
            loop {
                line.clear();
                let bytes = reader
                    .read_line(&mut line)
                    .with_context(|| format!("failed to read event log: {file_path:?}"))?;
                if bytes == 0 {
                    break;
                }
                line_no += 1;
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(seq) = fast_extract_seq(trimmed) {
                    if seq <= from_seq {
                        continue;
                    }
                } else {
                    match serde_json::from_str::<SeqProbe>(trimmed) {
                        Ok(probe) if probe.seq <= from_seq => continue,
                        Ok(_) => {}
                        Err(error) => {
                            if !line.ends_with('\n') && reader.fill_buf()?.is_empty() {
                                tracing::warn!(
                                    path = %file_path.display(),
                                    line = line_no,
                                    %error,
                                    "ignoring crash-truncated trailing line during replay_since"
                                );
                                break;
                            }
                            anyhow::bail!("invalid event log line {line_no}: {error}");
                        }
                    }
                }
                match serde_json::from_str::<Envelope>(trimmed) {
                    Ok(env) if env.seq > from_seq => events.push(env),
                    Ok(_) => {}
                    Err(error) => {
                        if !line.ends_with('\n') && reader.fill_buf()?.is_empty() {
                            tracing::warn!(
                                path = %file_path.display(),
                                line = line_no,
                                %error,
                                "ignoring crash-truncated trailing line during replay_since"
                            );
                            break;
                        }
                        anyhow::bail!("invalid event log line {line_no}: {error}");
                    }
                }
            }
        }
        validate_and_sort(events)
    }

    /// Zero-re-serialization resync: stream raw JSON lines with `seq > from_seq`
    /// across rotated backups and active `.jsonl`, validating `(seq, event_id)`
    /// without parsing full `RunEvent` payloads or re-serializing back to JSON.
    pub fn replay_raw_lines_since(path: &std::path::Path, from_seq: u64) -> Result<Vec<String>> {
        let mut entries: Vec<(u64, String, String)> = Vec::new();
        let mut line = String::new();

        for (file_path, is_backup) in Self::collect_replay_paths(path) {
            let file = match File::open(&file_path) {
                Ok(f) => f,
                Err(err) if is_backup && err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("failed to read event log: {file_path:?}"));
                }
            };
            let mut reader = BufReader::with_capacity(EVENT_LOG_BUF_CAPACITY, file);
            let mut line_no = 0usize;
            loop {
                line.clear();
                let bytes = reader
                    .read_line(&mut line)
                    .with_context(|| format!("failed to read event log: {file_path:?}"))?;
                if bytes == 0 {
                    break;
                }
                line_no += 1;
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(seq) = fast_extract_seq(trimmed)
                    && seq <= from_seq
                {
                    continue;
                }
                match serde_json::from_str::<SeqIdProbe>(trimmed) {
                    Ok(probe) if probe.seq > from_seq => {
                        entries.push((probe.seq, probe.event_id, trimmed.to_owned()));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        if !line.ends_with('\n') && reader.fill_buf()?.is_empty() {
                            tracing::warn!(
                                path = %file_path.display(),
                                line = line_no,
                                %error,
                                "ignoring crash-truncated trailing line during replay_raw_lines_since"
                            );
                            break;
                        }
                        anyhow::bail!("invalid event log line {line_no}: {error}");
                    }
                }
            }
        }

        entries.sort_by_key(|(seq, _, _)| *seq);
        let mut deduped: Vec<(u64, String, String)> = Vec::with_capacity(entries.len());
        for entry in entries {
            if let Some(prev) = deduped.last()
                && prev.0 == entry.0
            {
                if prev.1 != entry.1 {
                    anyhow::bail!(
                        "conflicting events at sequence {}: {} != {}",
                        entry.0,
                        prev.1,
                        entry.1
                    );
                }
                continue;
            }
            deduped.push(entry);
        }
        Ok(deduped.into_iter().map(|(_, _, raw)| raw).collect())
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
            if path.extension().and_then(|e| e.to_str()) == Some("jsonl")
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                run_ids.push(stem.to_string());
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

#[derive(Deserialize)]
struct SeqProbe {
    seq: u64,
}

#[derive(Deserialize)]
struct SeqIdProbe {
    seq: u64,
    event_id: String,
}

/// Fast-path extraction of `"seq":<u64>` when serialized in canonical `Envelope`
/// field order (`{"seq":123,...}`). Avoids full JSON lexing of skipped lines.
#[inline]
fn fast_extract_seq(trimmed: &str) -> Option<u64> {
    let rest = trimmed.strip_prefix("{\"seq\":")?;
    if !trimmed.ends_with('}') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut i = 0usize;
    let mut val: u64 = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        val = val.checked_mul(10)?.checked_add((bytes[i] - b'0') as u64)?;
        i += 1;
    }
    if i > 0 && matches!(bytes.get(i), Some(b',') | Some(b'}')) {
        Some(val)
    } else {
        None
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

    #[test]
    fn prune_old_logs_enforces_count_and_byte_caps() {
        let dir = TempDir::new().unwrap();
        for i in 0..6 {
            let p = dir.path().join(format!("run-{i}.jsonl"));
            std::fs::write(&p, vec![b'x'; 100]).unwrap();
            // Sleep slightly so mtime ordering is distinct on fast filesystems.
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        // Enforce file cap = 3 (byte cap generous).
        let removed = EventLog::prune_old_logs(dir.path(), 3, 10_000);
        assert_eq!(removed, 3);
        let remaining: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(remaining.len(), 3);

        // Enforce byte cap = 150 bytes (keeps newest 1 file of 100 bytes).
        let removed_bytes = EventLog::prune_old_logs(dir.path(), 10, 150);
        assert_eq!(removed_bytes, 2);
        let remaining: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(remaining.len(), 1);
    }

    #[test]
    fn load_and_replay_tolerate_crash_truncated_eof_line_and_span_rotations() {
        let dir = TempDir::new().unwrap();
        let make_env = |seq: u64, text: &str| Envelope {
            seq,
            event_id: format!("e{seq}"),
            run_id: "run-crash".into(),
            session_id: None,
            turn_id: None,
            parent_call_id: None,
            ts: chrono::Utc::now(),
            event: RunEvent::RunCompleted {
                final_text: text.to_string(),
            },
        };

        let payload = "p".repeat(180);
        let active_path = dir.path().join("run-crash.jsonl");
        {
            let mut log =
                EventLog::new("run-crash", dir.path().to_str().unwrap()).with_rotation(300, 2);
            let raw0 = log
                .append_returning_json(&make_env(0, &payload), true)
                .unwrap();
            assert!(raw0.starts_with("{\"seq\":0,"));
            log.append_returning_json(&make_env(1, &payload), true)
                .unwrap();
            log.append_returning_json(&make_env(2, &payload), true)
                .unwrap();
        }

        // Simulate a sudden crash/power loss mid-write at EOF (partial JSON, no trailing newline).
        {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&active_path)
                .unwrap();
            file.write_all(b"{\"seq\":3,\"event_id\":\"e3\",\"run_id\":\"run-cra")
                .unwrap();
            file.flush().unwrap();
        }

        // EventLog::load on active file recovers seq=2 and drops truncated seq=3.
        let loaded = EventLog::load(&active_path).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].seq, 2);

        // replay_since and replay_raw_lines_since span .jsonl.2 -> .jsonl.1 -> .jsonl
        // and tolerate the crash-truncated trailing line.
        let replayed = EventLog::replay_since(&active_path, 0).unwrap();
        assert_eq!(
            replayed.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![1, 2]
        );

        let raw_lines = EventLog::replay_raw_lines_since(&active_path, 0).unwrap();
        assert_eq!(raw_lines.len(), 2);
        assert!(raw_lines[0].starts_with("{\"seq\":1,"));
        assert!(raw_lines[1].starts_with("{\"seq\":2,"));

        // Mid-file corruption (terminated with newline and followed by more data)
        // must still be rejected loudly.
        let corrupt_path = dir.path().join("run-corrupt.jsonl");
        std::fs::write(&corrupt_path, "{broken-mid-file}\n{\"seq\":1}\n").unwrap();
        assert!(EventLog::load(&corrupt_path).is_err());
        assert!(EventLog::replay_raw_lines_since(&corrupt_path, 0).is_err());
    }
}
