use chrono::Utc;

use super::types::{SessionArtifact, classify_artifact_kind};

pub(super) fn meta_modified_rfc3339(meta: &std::fs::Metadata) -> String {
    meta.modified()
        .ok()
        .map(|ts| chrono::DateTime::<Utc>::from(ts).to_rfc3339())
        .unwrap_or_else(|| Utc::now().to_rfc3339())
}

pub(super) fn scan_session_artifacts_dir(
    session_id: &str,
    root: &std::path::Path,
    dir: &std::path::Path,
    out: &mut std::collections::BTreeMap<String, SessionArtifact>,
    max_items: usize,
) {
    if out.len() >= max_items {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= max_items {
            break;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.file_type().is_dir() {
            scan_session_artifacts_dir(session_id, root, &path, out, max_items);
        } else if meta.file_type().is_file() {
            let abs = path.to_string_lossy().to_string();
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.entry(abs.clone()).or_insert_with(|| {
                let ts = meta_modified_rfc3339(&meta);
                SessionArtifact {
                    id: format!("disk:{rel}"),
                    session_id: session_id.to_string(),
                    prompt_id: String::new(),
                    kind: classify_artifact_kind(&path).to_string(),
                    name: name_str.to_string(),
                    path: abs,
                    relative_path: rel,
                    source_tool: "workspace".to_string(),
                    size_bytes: meta.len(),
                    created_at: ts.clone(),
                    updated_at: ts,
                }
            });
        }
    }
}

// ── Trait for subagent result compatibility ──────────────────────────

/// Trait for subagent result types that can be saved as sessions.
pub trait SubagentResultLike {
    fn summary_for_session(&self) -> String;
}

impl SubagentResultLike for crate::subagent::SubagentResult {
    fn summary_for_session(&self) -> String {
        format!(
            "[Subagent '{}'] iterations={} success={}\n{}",
            self.subagent_id, self.iterations_used, self.success, self.output
        )
    }
}
