use tauri::State;

use crate::commands_messaging::attachment_under_agverse;
use crate::state::AppState;

#[tauri::command]
pub async fn list_directory(
    path: Option<String>,
) -> Result<Vec<std::collections::HashMap<String, String>>, String> {
    tokio::task::spawn_blocking(move || {
        let target_path = match path {
            Some(p) => std::path::PathBuf::from(p),
            None => std::env::current_dir().map_err(|e| e.to_string())?,
        };

        let mut entries = Vec::new();
        let dir_entries = std::fs::read_dir(&target_path).map_err(|e| e.to_string())?;

        for entry in dir_entries {
            let entry = entry.map_err(|e| e.to_string())?;
            let metadata = entry.metadata().map_err(|e| e.to_string())?;
            let mut info = std::collections::HashMap::new();
            info.insert(
                "name".to_string(),
                entry.file_name().to_string_lossy().to_string(),
            );
            info.insert(
                "type".to_string(),
                if metadata.is_dir() {
                    "dir".to_string()
                } else {
                    "file".to_string()
                },
            );
            info.insert("size".to_string(), metadata.len().to_string());
            entries.push(info);
        }

        entries.sort_by(|a, b| {
            let a_is_dir = a.get("type").map(|t| t == "dir").unwrap_or(false);
            let b_is_dir = b.get("type").map(|t| t == "dir").unwrap_or(false);
            match (a_is_dir, b_is_dir) {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => a.get("name").cmp(&b.get("name")),
            }
        });

        Ok(entries)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn search_files(
    query: String,
    path: Option<String>,
) -> Result<Vec<std::collections::HashMap<String, String>>, String> {
    tokio::task::spawn_blocking(move || {
        let target_path = match path {
            Some(p) => std::path::PathBuf::from(p),
            None => std::env::current_dir().map_err(|e| e.to_string())?,
        };

        let mut entries = Vec::new();
        let mut stack = vec![target_path.clone()];
        let query_lower = query.to_lowercase();

        let ignore_dirs = vec![
            ".git",
            "node_modules",
            "target",
            "dist",
            "build",
            ".svelte-kit",
            ".next",
            ".vscode",
        ];

        while let Some(current) = stack.pop() {
            if entries.len() >= 50 {
                break;
            }

            if let Ok(dir_entries) = std::fs::read_dir(&current) {
                for entry in dir_entries.flatten() {
                    let file_name = entry.file_name().to_string_lossy().to_string();

                    if let Ok(metadata) = entry.metadata() {
                        let is_dir = metadata.is_dir();

                        if is_dir
                            && (file_name.starts_with('.') && file_name != ".agverse"
                                || ignore_dirs.contains(&file_name.as_str()))
                        {
                            continue;
                        }

                        if !is_dir && file_name == ".DS_Store" {
                            continue;
                        }

                        let rel_path = entry
                            .path()
                            .strip_prefix(&target_path)
                            .map(|p| p.to_string_lossy().to_string())
                            .unwrap_or(file_name.clone());

                        if query.is_empty()
                            || file_name.to_lowercase().contains(&query_lower)
                            || rel_path.to_lowercase().contains(&query_lower)
                        {
                            let mut info = std::collections::HashMap::new();
                            info.insert("name".to_string(), rel_path);
                            info.insert(
                                "type".to_string(),
                                if is_dir {
                                    "dir".to_string()
                                } else {
                                    "file".to_string()
                                },
                            );
                            entries.push(info);

                            if entries.len() >= 50 {
                                break;
                            }
                        }

                        if is_dir {
                            stack.push(entry.path());
                        }
                    }
                }
            }
        }

        entries.sort_by(|a, b| {
            let a_is_dir = a.get("type").map(|t| t == "dir").unwrap_or(false);
            let b_is_dir = b.get("type").map(|t| t == "dir").unwrap_or(false);
            match (a_is_dir, b_is_dir) {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => a.get("name").cmp(&b.get("name")),
            }
        });

        Ok(entries)
    })
    .await
    .map_err(|e| e.to_string())?
}

// ── Config commands ──────────────────────────────────────────────────

#[tauri::command]
pub async fn list_projects(state: State<'_, AppState>) -> Result<Vec<agent_core::Project>, String> {
    let storage = state.storage.clone();
    tokio::task::spawn_blocking(move || {
        agent_core::ProjectManager::new(storage)
            .list()
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("list_projects task failed: {e}"))?
}

#[tauri::command]
pub async fn create_project(
    state: State<'_, AppState>,
    path: String,
) -> Result<agent_core::Project, String> {
    let pm = state.project_manager.clone();
    tokio::task::spawn_blocking(move || {
        let pm = pm.lock();
        pm.create(&path).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("create_project task failed: {e}"))?
}

#[tauri::command]
pub async fn create_new_project(
    state: State<'_, AppState>,
    name: String,
    path: String,
) -> Result<agent_core::Project, String> {
    let pm = state.project_manager.clone();
    tokio::task::spawn_blocking(move || {
        let pm = pm.lock();
        pm.create_new(&name, &path).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("create_new_project task failed: {e}"))?
}

#[tauri::command]
pub fn get_documents_dir() -> Result<String, String> {
    agent_core::documents_dir()
        .map(|p| p.to_string_lossy().to_string())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn get_default_project_path(name: String) -> Result<String, String> {
    agent_core::default_project_path(&name).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn set_project_pinned(
    state: State<'_, AppState>,
    project_id: String,
    pinned: bool,
) -> Result<bool, String> {
    let pm = state.project_manager.clone();
    tokio::task::spawn_blocking(move || {
        let pm = pm.lock();
        pm.set_pinned(&project_id, pinned)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("set_project_pinned task failed: {e}"))?
}

#[tauri::command]
pub async fn set_session_pinned(
    state: State<'_, AppState>,
    session_id: String,
    pinned: bool,
) -> Result<bool, String> {
    let sm = state.session_manager.clone();
    tokio::task::spawn_blocking(move || {
        sm.set_pinned(&session_id, pinned)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("set_session_pinned task failed: {e}"))?
}

#[tauri::command]
pub async fn delete_project(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<bool, String> {
    let pm = state.project_manager.clone();
    let sm = state.session_manager.clone();
    tokio::task::spawn_blocking(move || {
        let pm = pm.lock();
        pm.delete_with_session_manager(&project_id, &sm)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("delete_project task failed: {e}"))?
}

#[tauri::command]
pub async fn rename_project(
    state: State<'_, AppState>,
    project_id: String,
    new_name: String,
) -> Result<bool, String> {
    let pm = state.project_manager.clone();
    tokio::task::spawn_blocking(move || {
        let pm = pm.lock();
        pm.rename(&project_id, &new_name).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("rename_project task failed: {e}"))?
}

#[tauri::command]
pub fn open_in_explorer(path: String) -> Result<(), String> {
    tauri_plugin_opener::open_path(path, None::<&str>).map_err(|e| e.to_string())
}

/// Fetch a page and return its Open Graph / Twitter card image URL (absolute).
/// Used by featured web source cards so previews show real site images, not just favicons.
#[tauri::command]
pub async fn resolve_page_image(url: String) -> Result<Option<String>, String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Ok(None);
    }

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::limited(5))
        .user_agent(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 \
             (KHTML, like Gecko) Chrome/122.0.0.0 Safari/537.36",
        )
        .build()
        .map_err(|e| e.to_string())?;

    let resp = client
        .get(&url)
        .header("Accept", "text/html,application/xhtml+xml;q=0.9,*/*;q=0.8")
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !resp.status().is_success() {
        return Ok(None);
    }

    let final_url = resp.url().to_string();
    // Only need the head for og:image — cap bytes to keep this cheap.
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    let slice = if bytes.len() > 64_000 {
        &bytes[..64_000]
    } else {
        &bytes[..]
    };
    let html = String::from_utf8_lossy(slice);

    Ok(agent_core::tools::webfetch::resolve_og_image(
        &html, &final_url,
    ))
}

#[derive(serde::Serialize)]
pub(crate) struct GitBranchInfo {
    branches: Vec<String>,
    active: String,
}

#[tauri::command]
pub async fn list_git_branches(path: String) -> Result<GitBranchInfo, String> {
    tokio::task::spawn_blocking(move || {
        let output = std::process::Command::new("git")
            .args(["branch"])
            .current_dir(&path)
            .output()
            .map_err(|e| format!("Failed to run git branch: {}", e))?;
        if !output.status.success() {
            return Err(format!(
                "git branch failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut branches = Vec::new();
        let mut active = String::new();
        for line in stdout.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if let Some(b) = line.strip_prefix("* ") {
                let name = b.to_string();
                active = name.clone();
                branches.push(name);
            } else {
                branches.push(line.to_string());
            }
        }
        Ok(GitBranchInfo { branches, active })
    })
    .await
    .map_err(|e| format!("list_git_branches task failed: {e}"))?
}

#[tauri::command]
pub async fn switch_git_branch(path: String, branch: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let output = std::process::Command::new("git")
            .args(["checkout", &branch])
            .current_dir(&path)
            .output()
            .map_err(|e| format!("Failed to run git checkout: {}", e))?;
        if !output.status.success() {
            return Err(format!(
                "git checkout failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("switch_git_branch task failed: {e}"))?
}

#[tauri::command]
pub async fn get_project_sessions(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<Vec<agent_core::SidebarSessionMeta>, String> {
    let storage = state.storage.clone();
    tokio::task::spawn_blocking(move || {
        agent_core::ProjectManager::new(storage)
            .list_sessions_sidebar(&project_id)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("get_project_sessions task failed: {e}"))?
}

#[tauri::command]
pub async fn read_file(path: String) -> Result<String, String> {
    tokio::task::spawn_blocking(move || {
        let resolved_path = if path.starts_with("~/") {
            let home = agent_core::paths::get_agverse_dir()
                .parent()
                .ok_or_else(|| "Failed to get home dir".to_string())?
                .to_path_buf();
            home.join(&path[2..])
        } else {
            std::path::PathBuf::from(path)
        };
        std::fs::read_to_string(&resolved_path).map_err(|e| format!("Failed to read file: {e}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Read a session attachment as a `data:` URL for UI thumbnails / lightbox.
/// Accepts an absolute path or an `agverse://sessions/.../images/...` URL.
#[tauri::command]
pub async fn read_attachment_data_url(path: String) -> Result<String, String> {
    use base64::Engine;
    tokio::task::spawn_blocking(move || {
        let resolved = agent_core::resolve_attachment_ref(&path).map_err(|e| e.to_string())?;
        if !attachment_under_agverse(&resolved) {
            return Err("attachment path not allowed".to_string());
        }
        let bytes =
            std::fs::read(&resolved).map_err(|e| format!("failed to read attachment: {e}"))?;
        let mime = match resolved
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("png")
        {
            "jpg" | "jpeg" => "image/jpeg",
            "webp" => "image/webp",
            "gif" => "image/gif",
            "bmp" => "image/bmp",
            _ => "image/png",
        };
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        Ok(format!("data:{mime};base64,{b64}"))
    })
    .await
    .map_err(|e| e.to_string())?
}
