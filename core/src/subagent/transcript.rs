use crate::types::Message;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize, Serializer};
use std::io::{BufWriter, Write};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptOutcome {
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Aborted,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptDocument {
    pub runtime_id: String,
    pub scope: TranscriptScope,
    pub outcome: TranscriptOutcome,
    pub messages: Vec<Message>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptScope {
    pub session_id: Option<String>,
    pub parent_run_id: Option<String>,
}

/// Zero-copy serialization view over `Arc<Message>` slices with an optional
/// trailing partial assistant message (avoids cloning `Vec<Message>` on persist).
struct TranscriptMessagesRef<'a> {
    messages: &'a [Arc<Message>],
    trailing_partial: Option<Message>,
}

impl Serialize for TranscriptMessagesRef<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        use serde::ser::SerializeSeq;
        let extra = usize::from(self.trailing_partial.is_some());
        let mut seq = serializer.serialize_seq(Some(self.messages.len() + extra))?;
        for msg in self.messages {
            seq.serialize_element(msg.as_ref())?;
        }
        if let Some(ref partial) = self.trailing_partial {
            seq.serialize_element(partial)?;
        }
        seq.end()
    }
}

#[derive(Serialize)]
struct TranscriptDocumentRef<'a> {
    runtime_id: &'a str,
    scope: &'a TranscriptScope,
    outcome: TranscriptOutcome,
    messages: TranscriptMessagesRef<'a>,
}

/// Owns the durable recovery record for exactly one runtime subagent.
///
/// Checkpointing is O(1) via incremental `Arc<Message>` pushes and partial-text
/// updates without deep-cloning conversation history. Terminal paths call
/// `finalize_recorded` / `finalize`; if a future is aborted or unwinds first,
/// `Drop` synchronously materializes the latest checkpoint with an `aborted` outcome.
pub struct TranscriptRecorder {
    runtime_id: String,
    path: PathBuf,
    messages: Vec<Arc<Message>>,
    partial_assistant: Option<String>,
    finalized: bool,
    persisted: bool,
    scope: TranscriptScope,
}

impl TranscriptRecorder {
    pub fn new_in(root: &Path, runtime_id: &str) -> Result<Self> {
        let path = Self::path_in(root, runtime_id)?;
        let runtime_id = uuid::Uuid::parse_str(runtime_id)
            .context("transcript runtime id must be a UUID")?
            .to_string();
        Ok(Self {
            path,
            runtime_id,
            messages: Vec::new(),
            partial_assistant: None,
            finalized: false,
            persisted: false,
            scope: TranscriptScope::default(),
        })
    }

    pub fn path_in(root: &Path, runtime_id: &str) -> Result<PathBuf> {
        let runtime_id = uuid::Uuid::parse_str(runtime_id)
            .context("transcript runtime id must be a UUID")?
            .to_string();
        Ok(root.join(format!("{runtime_id}.transcript.json")))
    }

    pub fn in_default_root(runtime_id: &str) -> Option<Self> {
        let path = Self::default_path(runtime_id).ok()?;
        Self::new_in(path.parent()?, runtime_id).ok()
    }

    pub fn default_path(runtime_id: &str) -> Result<PathBuf> {
        let runtime_id = uuid::Uuid::parse_str(runtime_id)
            .context("transcript runtime id must be a UUID")?
            .to_string();
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .context("home directory unavailable")?;
        Self::path_in(
            &PathBuf::from(home).join(".agverse").join("subagents"),
            &runtime_id,
        )
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn set_scope(&mut self, session_id: Option<String>, parent_run_id: Option<String>) {
        self.scope = TranscriptScope {
            session_id,
            parent_run_id,
        };
    }

    pub fn persisted_path(&self) -> Option<&Path> {
        self.persisted.then_some(self.path.as_path())
    }

    /// O(1) incremental append of a committed canonical message.
    pub fn push_message(&mut self, message: Arc<Message>) {
        self.messages.push(message);
        self.partial_assistant = None;
    }

    /// Replace recorded canonical messages with shared `Arc` handles (used on history restore).
    pub fn set_messages_arc(&mut self, messages: Vec<Arc<Message>>) {
        self.messages = messages;
        self.partial_assistant = None;
    }

    /// O(partial_len) mid-stream checkpoint: updates only the streaming partial text
    /// without cloning or touching the committed message history.
    pub fn update_partial(&mut self, partial_assistant: Option<&str>) {
        match partial_assistant.filter(|text| !text.trim().is_empty()) {
            Some(text) => match &mut self.partial_assistant {
                Some(buf) => buf.clone_from(&text.to_string()),
                None => self.partial_assistant = Some(text.to_string()),
            },
            None => self.partial_assistant = None,
        }
    }

    /// Update partial assistant text from an already-owned String (zero extra allocation).
    pub fn update_partial_owned(&mut self, partial_assistant: String) {
        if partial_assistant.trim().is_empty() {
            self.partial_assistant = None;
        } else {
            self.partial_assistant = Some(partial_assistant);
        }
    }

    pub fn checkpoint(&mut self, messages: &[Message], partial_assistant: Option<&str>) {
        self.messages = messages.iter().cloned().map(Arc::new).collect();
        self.update_partial(partial_assistant);
    }

    /// Finalize and persist using already-recorded `Arc<Message>` history (zero deep clones).
    pub fn finalize_recorded(&mut self, outcome: TranscriptOutcome) -> Result<PathBuf> {
        if matches!(outcome, TranscriptOutcome::Succeeded) {
            self.partial_assistant = None;
        }
        self.persist(outcome)?;
        self.finalized = true;
        self.persisted = true;
        Ok(self.path.clone())
    }

    /// Finalize with an explicit `Arc<Message>` slice (shallow refcount copy only).
    pub fn finalize_arc(
        &mut self,
        messages: &[Arc<Message>],
        outcome: TranscriptOutcome,
    ) -> Result<PathBuf> {
        self.messages = messages.to_vec();
        self.finalize_recorded(outcome)
    }

    pub fn finalize(
        &mut self,
        messages: &[Message],
        outcome: TranscriptOutcome,
    ) -> Result<PathBuf> {
        self.messages = messages.iter().cloned().map(Arc::new).collect();
        self.finalize_recorded(outcome)
    }

    pub fn read(path: &Path) -> Result<TranscriptDocument> {
        let bytes =
            std::fs::read(path).with_context(|| format!("read transcript {}", path.display()))?;
        serde_json::from_slice(&bytes)
            .with_context(|| format!("parse transcript {}", path.display()))
    }

    pub fn read_in(
        root: &Path,
        runtime_id: &str,
        expected_scope: &TranscriptScope,
    ) -> Result<TranscriptDocument> {
        let canonical_root = std::fs::canonicalize(root)
            .with_context(|| format!("canonicalize transcript root {}", root.display()))?;
        let target = Self::path_in(root, runtime_id)?;
        let canonical_target = std::fs::canonicalize(&target)
            .with_context(|| format!("canonicalize transcript {}", target.display()))?;
        if !canonical_target.starts_with(&canonical_root) {
            anyhow::bail!("transcript path escapes its configured root");
        }
        let document = Self::read(&canonical_target)?;
        if &document.scope != expected_scope {
            anyhow::bail!("transcript does not belong to the requesting run/session");
        }
        Ok(document)
    }

    fn persist(&self, outcome: TranscriptOutcome) -> Result<()> {
        let trailing_partial = self
            .partial_assistant
            .as_deref()
            .map(Message::assistant);
        let document = TranscriptDocumentRef {
            runtime_id: &self.runtime_id,
            scope: &self.scope,
            outcome,
            messages: TranscriptMessagesRef {
                messages: &self.messages,
                trailing_partial,
            },
        };
        let parent = self
            .path
            .parent()
            .context("transcript path has no parent")?;
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create transcript directory {}", parent.display()))?;
        #[cfg(unix)]
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("secure transcript directory {}", parent.display()))?;
        let temporary = parent.join(format!(".{}.{}.tmp", self.runtime_id, uuid::Uuid::new_v4()));
        let publish = (|| -> Result<()> {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            options.mode(0o600);
            let file = options
                .open(&temporary)
                .with_context(|| format!("create transcript checkpoint {}", temporary.display()))?;
            let mut writer = BufWriter::with_capacity(32 * 1024, file);
            serde_json::to_writer(&mut writer, &document)
                .with_context(|| format!("write transcript checkpoint {}", temporary.display()))?;
            writer
                .flush()
                .with_context(|| format!("flush transcript checkpoint {}", temporary.display()))?;
            drop(writer);
            std::fs::rename(&temporary, &self.path)
                .with_context(|| format!("publish transcript {}", self.path.display()))?;
            Ok(())
        })();
        if publish.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        publish?;
        Ok(())
    }
}

impl Drop for TranscriptRecorder {
    fn drop(&mut self) {
        if !self.finalized {
            if let Err(error) = self.persist(TranscriptOutcome::Aborted) {
                tracing::warn!(
                    runtime_id = %self.runtime_id,
                    error = %error,
                    "Failed to persist aborted subagent transcript"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{TranscriptOutcome, TranscriptRecorder, TranscriptScope};
    use crate::types::Message;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn dropped_recorder_materializes_recoverable_partial_transcript() {
        let temp = tempfile::tempdir().expect("tempdir");
        let runtime_id = "550e8400-e29b-41d4-a716-446655440000";
        let path = {
            let mut recorder =
                TranscriptRecorder::new_in(temp.path(), runtime_id).expect("valid recorder");
            recorder.checkpoint(
                &[Message::user("inspect runtime")],
                Some("partial provider output"),
            );
            recorder.path().to_path_buf()
        };

        let persisted = TranscriptRecorder::read(&path).expect("persisted transcript");
        assert_eq!(persisted.outcome, TranscriptOutcome::Aborted);
        assert_eq!(persisted.messages.len(), 2);
        assert_eq!(
            persisted.messages[1].content.as_deref(),
            Some("partial provider output")
        );
    }

    #[cfg(unix)]
    #[test]
    fn scoped_reader_rejects_a_transcript_symlink_outside_its_root() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("transcripts");
        std::fs::create_dir(&root).unwrap();
        let runtime_id = "550e8400-e29b-41d4-a716-446655440000";
        let outside = temp.path().join("outside.json");
        std::fs::write(&outside, "{}").unwrap();
        symlink(
            &outside,
            TranscriptRecorder::path_in(&root, runtime_id).unwrap(),
        )
        .unwrap();

        assert!(
            TranscriptRecorder::read_in(&root, runtime_id, &TranscriptScope::default()).is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn persisted_transcripts_are_private_to_the_current_user() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("transcripts");
        let runtime_id = "550e8400-e29b-41d4-a716-446655440001";
        let mut recorder = TranscriptRecorder::new_in(&root, runtime_id).unwrap();
        let path = recorder
            .finalize(&[Message::user("secret")], TranscriptOutcome::Succeeded)
            .unwrap();
        assert_eq!(
            std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
