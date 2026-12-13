use std::path::PathBuf;

/// Gets the root `.agverse` directory. Usually `~/.agverse`.
pub fn get_agverse_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("~"))
        .join(".agverse")
}

/// Gets the memory database path. Usually `~/.agverse/memory.db`.
pub fn get_memory_db_path() -> PathBuf {
    get_agverse_dir().join("memory.db")
}

/// Gets the local cache file for public model specification metadata:
/// `~/.agverse/cache/model_catalog.json`.
pub fn get_model_catalog_cache_path() -> PathBuf {
    get_agverse_dir().join("cache").join("model_catalog.json")
}

/// Gets the run event logs directory. Usually `~/.agverse/runs/`.
pub fn get_runs_dir() -> PathBuf {
    get_agverse_dir().join("runs")
}

/// Managed swarm workspaces. Usually `~/.agverse/swarms/`.
pub fn swarms_dir() -> PathBuf {
    get_agverse_dir().join("swarms")
}

/// Durable Channel homes. Usually `~/.agverse/channels/`.
pub fn channels_dir() -> PathBuf {
    get_agverse_dir().join("channels")
}

/// One Channel's directory: `…/channels/<channel_id>/`.
pub fn channel_dir(channel_id: &str) -> PathBuf {
    channels_dir().join(channel_id)
}

/// Exclusive Channel workspace (tool cwd): `…/channels/<channel_id>/workspace`.
pub fn channel_workspace_dir(channel_id: &str) -> PathBuf {
    channel_dir(channel_id).join("workspace")
}

/// Recovery transcripts for a Channel: `…/channels/<channel_id>/transcripts`.
pub fn channel_transcripts_dir(channel_id: &str) -> PathBuf {
    channel_dir(channel_id).join("transcripts")
}

/// Default subagent recovery transcript directory: `~/.agverse/subagents/`.
pub fn subagents_dir() -> PathBuf {
    get_agverse_dir().join("subagents")
}

/// Transcript dump beside a Channel/Swarm `…/workspace`, or under
/// `~/.agverse/subagents/<workspace-hash>` so user git repositories are never
/// polluted with `.transcripts/` directories.
pub fn transcripts_dir_for_workspace(working_dir: &std::path::Path) -> PathBuf {
    if working_dir.file_name().and_then(|name| name.to_str()) == Some("workspace") {
        working_dir
            .parent()
            .map(|parent| parent.join("transcripts"))
            .unwrap_or_else(subagents_dir)
    } else {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(working_dir.to_string_lossy().as_bytes());
        let digest = hex::encode(hasher.finalize());
        subagents_dir().join(&digest[..16])
    }
}

/// Scratch workspace for one swarm run: `…/swarms/<run_id>/workspace`.
pub fn swarm_workspace_dir(run_id: &str) -> PathBuf {
    swarms_dir().join(run_id).join("workspace")
}

/// Gets the reflector skills directory. Usually `~/.agverse/skills/`.
pub fn get_skills_dir() -> PathBuf {
    get_agverse_dir().join("skills")
}

/// Gets the diff observer snapshots directory. Usually `~/.agverse/snapshots/`.
pub fn get_snapshots_dir() -> PathBuf {
    get_agverse_dir().join("snapshots")
}

/// Gets the CLI history directory. Usually `~/.agverse_history/`.
pub fn get_cli_history_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("~"))
        .join(".agverse_history")
}

/// Gets the global project instruction file path. Usually `~/.agverse/agverse.md`.
pub fn get_global_agverse_md_path() -> PathBuf {
    get_agverse_dir().join("agverse.md")
}

/// Root directory for per-agent persistent persona files: `~/.agverse/agents/`.
pub fn agents_dir() -> PathBuf {
    get_agverse_dir().join("agents")
}

/// One custom agent's private home directory: `~/.agverse/agents/<sanitized_id>/`.
pub fn agent_dir(agent_id: &str) -> PathBuf {
    let safe: String = agent_id
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let folder = if safe.is_empty() {
        "unknown".to_string()
    } else {
        safe
    };
    agents_dir().join(folder)
}

/// One custom agent's curated Markdown persona memory notebook:
/// `~/.agverse/agents/<sanitized_id>/memory.md`.
pub fn agent_memory_md_path(agent_id: &str) -> PathBuf {
    agent_dir(agent_id).join("memory.md")
}

/// Session directory: `~/.agverse/sessions/<session_id>/`.
pub fn session_dir(session_id: &str) -> PathBuf {
    get_agverse_dir().join("sessions").join(session_id)
}

/// Session-scoped artifacts directory: `~/.agverse/sessions/<session_id>/artifacts/`.
///
/// Storing planning documents (`plan.md`, `walkthrough.md`, etc.) and session
/// deliverables here keeps them persistent across prompts within the same
/// session without polluting the user's project workspace.
pub fn session_artifacts_dir(session_id: &str) -> PathBuf {
    session_dir(session_id).join("artifacts")
}

/// Root directory for isolated Project Chat workspaces: `~/.agverse/worktrees/`.
pub fn session_worktrees_dir() -> PathBuf {
    get_agverse_dir().join("worktrees")
}

/// Metadata + workspace container for one isolated session:
/// `~/.agverse/worktrees/<session_id>/`.
pub fn session_worktree_meta_dir(session_id: &str) -> PathBuf {
    session_worktrees_dir().join(session_id)
}

/// Isolated execution workspace directory (tool cwd) for one session:
/// `~/.agverse/worktrees/<session_id>/workspace`.
pub fn session_worktree_dir(session_id: &str) -> PathBuf {
    session_worktree_meta_dir(session_id).join("workspace")
}

/// Oversized tool-output spills for a session: `…/sessions/<id>/tool_spills/`.
pub fn session_tool_spills_dir(session_id: &str) -> PathBuf {
    session_dir(session_id).join("tool_spills")
}

/// Global fallback spills when no session id: `~/.agverse/tool_spills/`.
pub fn global_tool_spills_dir() -> PathBuf {
    get_agverse_dir().join("tool_spills")
}

/// Absolute path for a single spilled tool result (`<call_id>.txt`).
pub fn tool_spill_path(session_id: Option<&str>, call_id: &str) -> PathBuf {
    let safe: String = call_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = if safe.is_empty() {
        format!("{}.txt", uuid_like())
    } else {
        format!("{safe}.txt")
    };
    match session_id {
        Some(sid) => session_tool_spills_dir(sid).join(name),
        None => global_tool_spills_dir().join(name),
    }
}

fn uuid_like() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos:x}")
}

/// Mid-run crash snapshot: `~/.agverse/sessions/<session_id>/messages.json`.
pub fn session_messages_snapshot_path(session_id: &str) -> PathBuf {
    session_dir(session_id).join("messages.json")
}

/// Prompt folder: `~/.agverse/sessions/<session_id>/<prompt_id>/`.
pub fn prompt_dir(session_id: &str, prompt_id: &str) -> PathBuf {
    session_dir(session_id).join(prompt_id)
}

/// User image attachments for a prompt: `…/<prompt_id>/images/`.
pub fn prompt_images_dir(session_id: &str, prompt_id: &str) -> PathBuf {
    prompt_dir(session_id, prompt_id).join("images")
}

/// Returns true when `path` is a bare planning artifact filename (no directory
/// components): `plan.md`, `implementation_plan.md`, `walkthrough.md`, or `task.md`.
pub fn is_planning_artifact_filename(path: &str) -> bool {
    let path_obj = std::path::Path::new(path);
    let mut components = path_obj.components();
    let is_bare_filename = matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none();
    if !is_bare_filename {
        return false;
    }
    let file_name = path_obj.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let name_lower = file_name.to_lowercase();
    matches!(
        name_lower.as_str(),
        "plan.md" | "implementation_plan.md" | "walkthrough.md" | "task.md"
    )
}

/// Redirect bare planning artifacts (`plan.md`, `implementation_plan.md`,
/// `walkthrough.md`, `task.md`) into the session-scoped artifacts folder
/// (`~/.agverse/sessions/<session_id>/artifacts/<file_name>`).
///
/// Paths with directory components (e.g. `docs/PLAN.md`, `/repo/plan.md`) and
/// image files (`.png`, `.jpg`, `.jpeg`, `.webp`, `.gif`) are never redirected
/// so workspace documents and assets resolve to their real workspace locations.
pub fn redirect_if_session_artifact(path: &str, session_id: &str) -> PathBuf {
    if is_planning_artifact_filename(path) {
        let file_name = std::path::Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(path);
        let dir = session_artifacts_dir(session_id);
        let _ = std::fs::create_dir_all(&dir);
        return dir.join(file_name);
    }
    PathBuf::from(path)
}

/// Redirect bare planning artifacts into the session-scoped artifacts folder.
///
/// Kept for API compatibility with callers that also pass `prompt_id`.
pub fn redirect_if_artifact(path: &str, session_id: &str, _prompt_id: &str) -> PathBuf {
    redirect_if_session_artifact(path, session_id)
}

/// Find an existing legacy prompt-scoped artifact (`sessions/<sid>/<pid>/<name>`)
/// when a session-level artifact does not exist yet (read-path backward compat).
pub fn find_legacy_prompt_artifact(
    session_id: &str,
    prompt_id: Option<&str>,
    file_name: &str,
) -> Option<PathBuf> {
    if let Some(pid) = prompt_id {
        let direct = prompt_dir(session_id, pid).join(file_name);
        if direct.is_file() {
            return Some(direct);
        }
    }
    let root = session_dir(session_id);
    let entries = std::fs::read_dir(&root).ok()?;
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let dir_name = entry.file_name();
        let dir_name = dir_name.to_string_lossy();
        if matches!(dir_name.as_ref(), "artifacts" | "tool_spills") {
            continue;
        }
        let candidate = path.join(file_name);
        if candidate.is_file() {
            let mtime = candidate
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(prev, _)| mtime > *prev) {
                best = Some((mtime, candidate));
            }
        }
    }
    best.map(|(_, path)| path)
}

/// Resolve a tool path under an optional working directory while preserving
/// session-scoped planning artifact redirection.
pub fn resolve_tool_path(
    path: &str,
    session_id: Option<&str>,
    _prompt_id: Option<&str>,
    working_dir: Option<&str>,
) -> PathBuf {
    let redirected = match session_id {
        Some(sid) => redirect_if_session_artifact(path, sid),
        None => PathBuf::from(path),
    };

    if redirected.is_absolute() {
        redirected
    } else if let Some(wd) = working_dir {
        PathBuf::from(wd).join(redirected)
    } else {
        redirected
    }
}

/// Resolve a tool path for reading/editing: prefers the session-scoped artifact
/// path and falls back to legacy per-prompt artifact files if present on disk.
pub fn resolve_tool_path_for_read(
    path: &str,
    session_id: Option<&str>,
    prompt_id: Option<&str>,
    working_dir: Option<&str>,
) -> PathBuf {
    let resolved = resolve_tool_path(path, session_id, prompt_id, working_dir);
    if !resolved.exists()
        && let Some(sid) = session_id
        && is_planning_artifact_filename(path)
        && let Some(file_name) = std::path::Path::new(path).file_name().and_then(|n| n.to_str())
        && let Some(legacy) = find_legacy_prompt_artifact(sid, prompt_id, file_name)
    {
        return legacy;
    }
    resolved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_and_prompt_layout() {
        let sid = "sess-a";
        let pid = "prompt-b";
        let session = session_dir(sid);
        assert!(session.ends_with("sessions/sess-a") || session.ends_with("sessions\\sess-a"));
        assert_eq!(prompt_dir(sid, pid), session.join(pid));
        assert_eq!(
            prompt_images_dir(sid, pid),
            session.join(pid).join("images")
        );
        assert_eq!(
            session_messages_snapshot_path(sid),
            session.join("messages.json")
        );
        assert!(
            channel_workspace_dir("ch-1").ends_with("channels/ch-1/workspace")
                || channel_workspace_dir("ch-1").ends_with("channels\\ch-1\\workspace")
        );
        assert!(
            swarm_workspace_dir("run-1").ends_with("swarms/run-1/workspace")
                || swarm_workspace_dir("run-1").ends_with("swarms\\run-1\\workspace")
        );
        assert_eq!(
            transcripts_dir_for_workspace(&channel_workspace_dir("ch-1")),
            channel_transcripts_dir("ch-1")
        );
        let repo_transcripts = transcripts_dir_for_workspace(PathBuf::from("/tmp/other").as_path());
        assert!(
            repo_transcripts.starts_with(subagents_dir()),
            "arbitrary workspace transcripts must live under ~/.agverse/subagents, not inside the repo: {}",
            repo_transcripts.display()
        );
        assert_eq!(
            repo_transcripts,
            transcripts_dir_for_workspace(PathBuf::from("/tmp/other").as_path()),
            "workspace transcript mapping must be deterministic"
        );
    }

    #[test]
    fn tool_spill_path_layout() {
        let p = tool_spill_path(Some("sess-a"), "call/1:xyz");
        assert!(
            p.ends_with("sessions/sess-a/tool_spills/call_1_xyz.txt")
                || p.ends_with("sessions\\sess-a\\tool_spills\\call_1_xyz.txt")
        );
        let global = tool_spill_path(None, "abc");
        assert!(
            global.ends_with("tool_spills/abc.txt") || global.ends_with("tool_spills\\abc.txt")
        );
    }

    #[test]
    fn redirect_artifacts_into_session_artifacts_dir() {
        let sid = "s1-redirect-test";
        let redirected_p1 = redirect_if_artifact("plan.md", sid, "p1");
        let redirected_p2 = redirect_if_artifact("plan.md", sid, "p2");
        assert_eq!(redirected_p1, session_artifacts_dir(sid).join("plan.md"));
        // Cross-prompt continuity: different prompt IDs resolve to the exact same plan file.
        assert_eq!(redirected_p1, redirected_p2);
        let resolved_no_prompt = resolve_tool_path("walkthrough.md", Some(sid), None, Some("/repo"));
        assert_eq!(
            resolved_no_prompt,
            session_artifacts_dir(sid).join("walkthrough.md")
        );
        let normal = redirect_if_artifact("src/main.rs", sid, "p1");
        assert_eq!(normal, PathBuf::from("src/main.rs"));
        assert!(is_planning_artifact_filename("PLAN.md"));
        assert!(!is_planning_artifact_filename("docs/plan.md"));
        assert!(!is_planning_artifact_filename("./plan.md"));
        assert!(!is_planning_artifact_filename("/tmp/plan.md"));
        let _ = std::fs::remove_dir_all(session_dir(sid));
    }

    #[test]
    fn never_hijack_repo_docs_or_images() {
        let sid = "s1";
        let pid = "p1";
        assert_eq!(
            resolve_tool_path("docs/PLAN.md", Some(sid), Some(pid), Some("/repo")),
            PathBuf::from("/repo/docs/PLAN.md")
        );
        assert_eq!(
            resolve_tool_path("/repo/plan.md", Some(sid), Some(pid), Some("/repo")),
            PathBuf::from("/repo/plan.md")
        );
        assert_eq!(
            resolve_tool_path("./plan.md", Some(sid), Some(pid), Some("/repo")),
            PathBuf::from("/repo/./plan.md")
        );
        for img in ["chart.png", "a/b.jpg", "photo.jpeg", "hero.webp", "anim.gif"] {
            assert_eq!(
                resolve_tool_path(img, Some(sid), Some(pid), Some("/repo")),
                PathBuf::from("/repo").join(img),
                "image {img} must not be redirected"
            );
        }
    }
}
