//! Shared workspace isolation engine for Project Chat sessions and Channels.
//!
//! Provides two complementary isolation strategies:
//! 1. **Git Worktree** (`IsolationKind::GitWorktree`): preferred whenever the
//!    source project is a Git repository with a valid `HEAD`. Creates an
//!    isolated worktree on a local branch (`<prefix>/<short_id>`), tracks the
//!    base commit, computes committed + uncommitted changes, applies changes
//!    back to the project working tree, and removes the worktree + branch on
//!    cleanup.
//! 2. **Copy-on-Write Snapshot** (`IsolationKind::CowClone`): used for non-Git
//!    directories (and freshly initialized Git repositories without a commit).
//!    Uses APFS `clonefile(2)` on macOS (falling back to `std::fs::copy` on
//!    other platforms/filesystems), skips heavy build/VCS caches, records a
//!    SHA-256 baseline manifest for exact Added/Modified/Deleted diffing and
//!    Apply Back, and enforces file-count / byte safety caps.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const BASE_COMMIT_FILE: &str = ".base_commit";
pub const COW_MANIFEST_FILE: &str = ".cow_manifest.json";

/// Directories skipped when scanning or CoW-cloning non-Git workspaces.
pub const IGNORED_WORKSPACE_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".venv",
    "venv",
    "__pycache__",
    "dist",
    "build",
    ".next",
    ".nuxt",
    ".cache",
    ".turbo",
    ".parcel-cache",
];

/// Safety cap for non-Git CoW snapshots (files).
pub const DEFAULT_MAX_COW_FILES: usize = 20_000;
/// Safety cap for non-Git CoW snapshots (bytes = 512 MiB).
pub const DEFAULT_MAX_COW_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionWorkspaceMode {
    #[default]
    Direct,
    Isolated,
}

impl SessionWorkspaceMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Isolated => "isolated",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "isolated" | "worktree" => Self::Isolated,
            _ => Self::Direct,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationKind {
    #[default]
    None,
    GitWorktree,
    CowClone,
}

impl IsolationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::GitWorktree => "git_worktree",
            Self::CowClone => "cow_clone",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "git_worktree" | "worktree" => Self::GitWorktree,
            "cow_clone" | "cow" => Self::CowClone,
            _ => Self::None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IsolatedWorkspaceProvision {
    pub workspace_dir: PathBuf,
    pub isolation_kind: IsolationKind,
    pub branch: Option<String>,
    pub base_commit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceChange {
    Upsert(PathBuf),
    Delete(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceDiffStatus {
    Added,
    Modified,
    Deleted,
}

impl WorkspaceDiffStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceDiffEntry {
    pub relative_path: String,
    pub status: WorkspaceDiffStatus,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyBackReport {
    pub applied_count: usize,
    pub upserted_paths: Vec<String>,
    pub deleted_paths: Vec<String>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CowBaselineEntry {
    size: u64,
    mtime_nanos: u128,
    sha256: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CowManifest {
    files: BTreeMap<String, CowBaselineEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffKind {
    Added,
    Modified,
    Deleted,
}

/// Short 8-char identifier suitable for branch names (`chat/<short>` / `channel/<short>`).
pub fn short_id(id: &str) -> &str {
    id.get(..8.min(id.len())).unwrap_or(id)
}

/// Returns true when `dir` has a `.git` entry (directory or worktree pointer file).
pub fn has_git_entry(dir: &Path) -> bool {
    let git_entry = dir.join(".git");
    git_entry.exists() || std::fs::symlink_metadata(&git_entry).is_ok()
}

/// Returns true when `dir` is a Git repository with at least one commit (`HEAD` resolves).
pub fn is_git_repo_with_head(dir: &Path) -> bool {
    if !has_git_entry(dir) {
        return false;
    }
    std::process::Command::new("git")
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .current_dir(dir)
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

/// Read the saved `.base_commit` inside `meta_dir`, if present.
pub fn read_base_commit(meta_dir: &Path) -> Option<String> {
    std::fs::read_to_string(meta_dir.join(BASE_COMMIT_FILE))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Provision an isolated workspace for `project_path` at `workspace_dir` (with
/// metadata files stored in `meta_dir`).
///
/// Automatically chooses `GitWorktree` for Git repositories with a valid `HEAD`,
/// or `CowClone` for non-Git directories (and empty Git repositories).
pub fn provision_isolated_workspace(
    project_path: &Path,
    meta_dir: &Path,
    workspace_dir: &Path,
    branch_prefix: &str,
    owner_id: &str,
) -> Result<IsolatedWorkspaceProvision> {
    provision_isolated_workspace_with_limits(
        project_path,
        meta_dir,
        workspace_dir,
        branch_prefix,
        owner_id,
        DEFAULT_MAX_COW_FILES,
        DEFAULT_MAX_COW_BYTES,
    )
}

pub fn provision_isolated_workspace_with_limits(
    project_path: &Path,
    meta_dir: &Path,
    workspace_dir: &Path,
    branch_prefix: &str,
    owner_id: &str,
    max_cow_files: usize,
    max_cow_bytes: u64,
) -> Result<IsolatedWorkspaceProvision> {
    if !project_path.is_dir() {
        bail!(
            "project directory does not exist: '{}'",
            project_path.display()
        );
    }

    std::fs::create_dir_all(meta_dir).with_context(|| {
        format!(
            "failed to create isolation metadata directory '{}'",
            meta_dir.display()
        )
    })?;

    if is_git_repo_with_head(project_path) {
        return provision_git_worktree(
            project_path,
            meta_dir,
            workspace_dir,
            branch_prefix,
            owner_id,
        );
    }

    provision_cow_clone(
        project_path,
        meta_dir,
        workspace_dir,
        max_cow_files,
        max_cow_bytes,
    )
}

/// Create a Git worktree at `workspace_dir` on `<branch_prefix>/<short_id>`.
pub fn provision_git_worktree(
    project_path: &Path,
    meta_dir: &Path,
    workspace_dir: &Path,
    branch_prefix: &str,
    owner_id: &str,
) -> Result<IsolatedWorkspaceProvision> {
    std::fs::create_dir_all(meta_dir)?;
    if workspace_dir.exists() {
        let empty = std::fs::read_dir(workspace_dir)?.next().is_none();
        if empty {
            let _ = std::fs::remove_dir(workspace_dir);
        }
    }

    let branch = format!("{branch_prefix}/{}", short_id(owner_id));
    let output = std::process::Command::new("git")
        .args([
            "worktree",
            "add",
            "-B",
            &branch,
            &workspace_dir.to_string_lossy(),
            "HEAD",
        ])
        .current_dir(project_path)
        .output()
        .with_context(|| format!("failed to spawn git worktree add for {owner_id}"))?;

    if !output.status.success() {
        bail!(
            "git worktree add failed for {owner_id}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    let mut base_commit = None;
    let rev = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(workspace_dir)
        .output()
        .with_context(|| format!("git rev-parse HEAD failed for {owner_id}"))?;
    if rev.status.success() {
        let sha = String::from_utf8_lossy(&rev.stdout).trim().to_string();
        if !sha.is_empty() {
            std::fs::write(meta_dir.join(BASE_COMMIT_FILE), format!("{sha}\n"))?;
            base_commit = Some(sha);
        }
    }

    Ok(IsolatedWorkspaceProvision {
        workspace_dir: workspace_dir.to_path_buf(),
        isolation_kind: IsolationKind::GitWorktree,
        branch: Some(branch),
        base_commit,
    })
}

/// Create a Copy-on-Write snapshot of a non-Git directory and persist its
/// SHA-256 baseline manifest for accurate Added/Modified/Deleted diffing.
fn provision_cow_clone(
    project_path: &Path,
    meta_dir: &Path,
    workspace_dir: &Path,
    max_files: usize,
    max_bytes: u64,
) -> Result<IsolatedWorkspaceProvision> {
    let canonical_src = std::fs::canonicalize(project_path).with_context(|| {
        format!(
            "failed to canonicalize project directory '{}'",
            project_path.display()
        )
    })?;

    // Preflight scan to enforce file-count and total-byte caps before cloning.
    let mut file_count = 0usize;
    let mut total_bytes = 0u64;
    count_cloneable_tree(
        &canonical_src,
        project_path,
        &mut file_count,
        &mut total_bytes,
        max_files,
        max_bytes,
    )?;

    std::fs::create_dir_all(workspace_dir).with_context(|| {
        format!(
            "failed to create isolated workspace directory '{}'",
            workspace_dir.display()
        )
    })?;

    let mut manifest = CowManifest::default();
    if let Err(err) = clone_tree_and_record(
        &canonical_src,
        project_path,
        workspace_dir,
        workspace_dir,
        &mut manifest,
    ) {
        let _ = std::fs::remove_dir_all(workspace_dir);
        return Err(err);
    }

    let manifest_json = serde_json::to_string_pretty(&manifest)
        .context("failed to serialize CoW baseline manifest")?;
    std::fs::write(meta_dir.join(COW_MANIFEST_FILE), manifest_json)
        .context("failed to write CoW baseline manifest")?;

    Ok(IsolatedWorkspaceProvision {
        workspace_dir: workspace_dir.to_path_buf(),
        isolation_kind: IsolationKind::CowClone,
        branch: None,
        base_commit: None,
    })
}

fn should_skip_dir_name(name: &str) -> bool {
    IGNORED_WORKSPACE_DIRS.contains(&name)
}

fn count_cloneable_tree(
    canonical_root: &Path,
    dir: &Path,
    file_count: &mut usize,
    total_bytes: &mut u64,
    max_files: usize,
    max_bytes: u64,
) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let path = entry.path();
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };

        if meta.file_type().is_symlink() {
            // Skip symlinks that escape the project root or point to directories.
            let Ok(resolved) = std::fs::canonicalize(&path) else {
                continue;
            };
            if !resolved.starts_with(canonical_root) || resolved.is_dir() {
                continue;
            }
        }

        if meta.file_type().is_dir() {
            if should_skip_dir_name(&name_str) {
                continue;
            }
            count_cloneable_tree(
                canonical_root,
                &path,
                file_count,
                total_bytes,
                max_files,
                max_bytes,
            )?;
        } else if meta.file_type().is_file() || meta.file_type().is_symlink() {
            *file_count += 1;
            *total_bytes = total_bytes.saturating_add(meta.len());
            if *file_count > max_files {
                bail!(
                    "non-Git project exceeds isolated snapshot limit ({max_files} files). \
                     Run `git init && git add -A && git commit` to use lightweight Git worktrees, \
                     or use Direct mode."
                );
            }
            if *total_bytes > max_bytes {
                let mb = max_bytes / (1024 * 1024);
                bail!(
                    "non-Git project exceeds isolated snapshot size limit ({mb} MiB). \
                     Run `git init && git add -A && git commit` to use lightweight Git worktrees, \
                     or use Direct mode."
                );
            }
        }
    }
    Ok(())
}

fn clone_tree_and_record(
    canonical_src_root: &Path,
    src_dir: &Path,
    dst_root: &Path,
    dst_dir: &Path,
    manifest: &mut CowManifest,
) -> Result<()> {
    for entry in std::fs::read_dir(src_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let src_path = entry.path();
        let meta = match std::fs::symlink_metadata(&src_path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };

        if meta.file_type().is_symlink() {
            let Ok(resolved) = std::fs::canonicalize(&src_path) else {
                continue;
            };
            if !resolved.starts_with(canonical_src_root) || resolved.is_dir() {
                continue;
            }
        }

        let dst_path = dst_dir.join(&name);
        if meta.file_type().is_dir() {
            if should_skip_dir_name(&name_str) {
                continue;
            }
            std::fs::create_dir_all(&dst_path)?;
            clone_tree_and_record(canonical_src_root, &src_path, dst_root, &dst_path, manifest)?;
        } else if meta.file_type().is_file() || meta.file_type().is_symlink() {
            cow_clone_file(&src_path, &dst_path)?;
            let dst_meta = std::fs::metadata(&dst_path)?;
            let rel = dst_path
                .strip_prefix(dst_root)
                .unwrap_or(&dst_path)
                .to_string_lossy()
                .replace('\\', "/");
            let sha = hash_file_sha256(&dst_path)?;
            manifest.files.insert(
                rel,
                CowBaselineEntry {
                    size: dst_meta.len(),
                    mtime_nanos: file_mtime_nanos(&dst_meta),
                    sha256: sha,
                },
            );
        }
    }
    Ok(())
}

/// Clone a single file using APFS `clonefile(2)` on macOS when supported,
/// falling back to `std::fs::copy` on non-APFS filesystems or other OSes.
pub fn cow_clone_file(src: &Path, dst: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        unsafe extern "C" {
            fn clonefile(
                src: *const libc::c_char,
                dst: *const libc::c_char,
                flags: u32,
            ) -> libc::c_int;
        }

        if let (Ok(c_src), Ok(c_dst)) = (
            CString::new(src.as_os_str().as_bytes()),
            CString::new(dst.as_os_str().as_bytes()),
        ) {
            if dst.exists() {
                let _ = std::fs::remove_file(dst);
            }
            // SAFETY: both pointers are valid NUL-terminated C strings.
            let rc = unsafe { clonefile(c_src.as_ptr(), c_dst.as_ptr(), 0) };
            if rc == 0 {
                return Ok(());
            }
        }
    }

    std::fs::copy(src, dst)
        .with_context(|| format!("failed to copy '{}' to '{}'", src.display(), dst.display()))?;
    Ok(())
}

fn file_mtime_nanos(meta: &std::fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn hash_file_sha256(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)
        .with_context(|| format!("failed to open '{}' for hashing", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// List changes in an isolated workspace compared to its base commit (Git) or
/// baseline manifest (CoW clone).
pub fn list_workspace_changes(
    isolation_kind: IsolationKind,
    workspace: &Path,
    meta_dir: &Path,
    base_commit_override: Option<&str>,
) -> Result<Vec<WorkspaceDiffEntry>> {
    if !workspace.exists() {
        return Ok(Vec::new());
    }

    match isolation_kind {
        IsolationKind::GitWorktree => {
            let base = base_commit_override
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| read_base_commit(meta_dir));
            list_git_workspace_diffs(workspace, base.as_deref())
        }
        IsolationKind::CowClone => list_cow_workspace_diffs(workspace, meta_dir),
        IsolationKind::None => {
            if has_git_entry(workspace) {
                let base = base_commit_override
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| read_base_commit(meta_dir));
                list_git_workspace_diffs(workspace, base.as_deref())
            } else if meta_dir.join(COW_MANIFEST_FILE).is_file() {
                list_cow_workspace_diffs(workspace, meta_dir)
            } else {
                Ok(Vec::new())
            }
        }
    }
}

/// Compute `WorkspaceChange` (Upsert/Delete) list for a git worktree using
/// both `git diff <base>..HEAD` (committed) and `git status --porcelain` (working tree).
pub fn git_worktree_changed_files(
    workspace: &Path,
    base_commit: Option<&str>,
) -> Result<Vec<WorkspaceChange>> {
    let entries = list_git_workspace_diffs(workspace, base_commit)?;
    Ok(entries
        .into_iter()
        .map(|entry| match entry.status {
            WorkspaceDiffStatus::Deleted => {
                WorkspaceChange::Delete(PathBuf::from(entry.relative_path))
            }
            WorkspaceDiffStatus::Added | WorkspaceDiffStatus::Modified => {
                WorkspaceChange::Upsert(PathBuf::from(entry.relative_path))
            }
        })
        .collect())
}

fn list_git_workspace_diffs(
    workspace: &Path,
    base_commit: Option<&str>,
) -> Result<Vec<WorkspaceDiffEntry>> {
    let mut map = BTreeMap::<PathBuf, DiffKind>::new();

    if let Some(base) = base_commit.map(str::trim).filter(|s| !s.is_empty()) {
        let range = format!("{base}..HEAD");
        let diff = std::process::Command::new("git")
            .args(["diff", "--name-status", "-z", &range])
            .current_dir(workspace)
            .output()
            .context("git diff in isolated workspace")?;
        if diff.status.success() {
            parse_git_diff_name_status_z(&diff.stdout, &mut map)?;
        } else {
            tracing::warn!(
                "git diff --name-status -z {} failed in '{}': {}",
                range,
                workspace.display(),
                String::from_utf8_lossy(&diff.stderr)
            );
        }
    }

    let status = std::process::Command::new("git")
        .args(["status", "--porcelain", "-z", "-uall"])
        .current_dir(workspace)
        .output()
        .context("git status in isolated workspace")?;
    if !status.status.success() {
        bail!(
            "git status failed in '{}': {}",
            workspace.display(),
            String::from_utf8_lossy(&status.stderr)
        );
    }
    parse_git_status_porcelain_z(&status.stdout, &mut map)?;

    let mut entries = Vec::with_capacity(map.len());
    for (rel_path, kind) in map {
        let rel_str = rel_path.to_string_lossy().replace('\\', "/");
        let size_bytes = match kind {
            DiffKind::Deleted => 0,
            DiffKind::Added | DiffKind::Modified => {
                std::fs::symlink_metadata(workspace.join(&rel_path))
                    .map(|m| m.len())
                    .unwrap_or(0)
            }
        };
        let status = match kind {
            DiffKind::Added => WorkspaceDiffStatus::Added,
            DiffKind::Modified => WorkspaceDiffStatus::Modified,
            DiffKind::Deleted => WorkspaceDiffStatus::Deleted,
        };
        entries.push(WorkspaceDiffEntry {
            relative_path: rel_str,
            status,
            size_bytes,
        });
    }
    entries.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(entries)
}

fn list_cow_workspace_diffs(workspace: &Path, meta_dir: &Path) -> Result<Vec<WorkspaceDiffEntry>> {
    let manifest_path = meta_dir.join(COW_MANIFEST_FILE);
    let manifest: CowManifest = if manifest_path.is_file() {
        let raw = std::fs::read_to_string(&manifest_path)
            .with_context(|| format!("failed to read '{}'", manifest_path.display()))?;
        serde_json::from_str(&raw).unwrap_or_default()
    } else {
        CowManifest::default()
    };

    let canonical_root = std::fs::canonicalize(workspace).ok();
    let mut current_files = BTreeSet::<String>::new();
    let mut diffs = Vec::new();

    scan_cow_workspace_diffs(
        workspace,
        canonical_root.as_deref(),
        workspace,
        &manifest,
        &mut current_files,
        &mut diffs,
    )?;

    for baseline_path in manifest.files.keys() {
        if !current_files.contains(baseline_path) {
            diffs.push(WorkspaceDiffEntry {
                relative_path: baseline_path.clone(),
                status: WorkspaceDiffStatus::Deleted,
                size_bytes: 0,
            });
        }
    }

    diffs.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(diffs)
}

fn scan_cow_workspace_diffs(
    root: &Path,
    canonical_root: Option<&Path>,
    dir: &Path,
    manifest: &CowManifest,
    seen: &mut BTreeSet<String>,
    diffs: &mut Vec<WorkspaceDiffEntry>,
) -> Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };

    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let path = entry.path();
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };

        if meta.file_type().is_symlink() {
            let Some(canon_root) = canonical_root else {
                continue;
            };
            let Ok(resolved) = std::fs::canonicalize(&path) else {
                continue;
            };
            if !resolved.starts_with(canon_root) || resolved.is_dir() {
                continue;
            }
        }

        if meta.file_type().is_dir() {
            if should_skip_dir_name(&name_str) {
                continue;
            }
            scan_cow_workspace_diffs(root, canonical_root, &path, manifest, seen, diffs)?;
        } else if meta.file_type().is_file() || meta.file_type().is_symlink() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            seen.insert(rel.clone());
            let file_meta = std::fs::metadata(&path)?;
            let size = file_meta.len();
            match manifest.files.get(&rel) {
                None => {
                    diffs.push(WorkspaceDiffEntry {
                        relative_path: rel,
                        status: WorkspaceDiffStatus::Added,
                        size_bytes: size,
                    });
                }
                Some(baseline) => {
                    let mtime = file_mtime_nanos(&file_meta);
                    let changed = if size != baseline.size {
                        true
                    } else if mtime != baseline.mtime_nanos {
                        hash_file_sha256(&path)? != baseline.sha256
                    } else {
                        false
                    };
                    if changed {
                        diffs.push(WorkspaceDiffEntry {
                            relative_path: rel,
                            status: WorkspaceDiffStatus::Modified,
                            size_bytes: size,
                        });
                    }
                }
            }
        }
    }
    Ok(())
}

/// Apply all detected changes from an isolated workspace back onto `project_root`.
pub fn apply_workspace_changes_back(
    isolation_kind: IsolationKind,
    workspace: &Path,
    meta_dir: &Path,
    project_root: &Path,
    base_commit_override: Option<&str>,
) -> Result<ApplyBackReport> {
    if !workspace.exists() {
        bail!("isolated workspace directory does not exist");
    }
    if !project_root.is_dir() {
        bail!(
            "target project directory does not exist: '{}'",
            project_root.display()
        );
    }

    let diffs = list_workspace_changes(isolation_kind, workspace, meta_dir, base_commit_override)?;
    if diffs.is_empty() {
        return Ok(ApplyBackReport {
            applied_count: 0,
            upserted_paths: Vec::new(),
            deleted_paths: Vec::new(),
            summary: "No workspace changes to apply.".to_string(),
        });
    }

    let changes: Vec<WorkspaceChange> = diffs
        .into_iter()
        .map(|d| match d.status {
            WorkspaceDiffStatus::Deleted => WorkspaceChange::Delete(PathBuf::from(d.relative_path)),
            WorkspaceDiffStatus::Added | WorkspaceDiffStatus::Modified => {
                WorkspaceChange::Upsert(PathBuf::from(d.relative_path))
            }
        })
        .collect();

    apply_changes_to_project(workspace, project_root, &changes)
}

/// Copy upserted paths and remove deleted paths from `workspace` onto `project_root`
/// with strict path-traversal and symlink-escape validation.
pub fn apply_changes_to_project(
    workspace: &Path,
    project_root: &Path,
    changes: &[WorkspaceChange],
) -> Result<ApplyBackReport> {
    let mut upserted_paths = Vec::new();
    let mut deleted_paths = Vec::new();

    for change in changes {
        match change {
            WorkspaceChange::Upsert(relative) => {
                let rel_str = relative.to_string_lossy().replace('\\', "/");
                let from = resolve_workspace_child(workspace, &rel_str)?;
                let to = resolve_workspace_child(project_root, &rel_str)?;
                let meta = match std::fs::symlink_metadata(&from) {
                    Ok(meta) => meta,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(err) => {
                        return Err(err)
                            .with_context(|| format!("failed to inspect '{}'", from.display()));
                    }
                };
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                if meta.file_type().is_dir() {
                    copy_dir_all(&from, &to)?;
                } else {
                    std::fs::copy(&from, &to).with_context(|| {
                        format!("failed to apply '{}' to '{}'", from.display(), to.display())
                    })?;
                }
                upserted_paths.push(rel_str);
            }
            WorkspaceChange::Delete(relative) => {
                let rel_str = relative.to_string_lossy().replace('\\', "/");
                let _ = resolve_workspace_child(workspace, &rel_str)?;
                let to = resolve_workspace_child(project_root, &rel_str)?;
                match std::fs::symlink_metadata(&to) {
                    Ok(meta) => {
                        if meta.file_type().is_dir() {
                            std::fs::remove_dir_all(&to).with_context(|| {
                                format!("failed to delete directory '{}'", to.display())
                            })?;
                        } else {
                            std::fs::remove_file(&to).with_context(|| {
                                format!("failed to delete file '{}'", to.display())
                            })?;
                        }
                        deleted_paths.push(rel_str);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => {
                        return Err(err)
                            .with_context(|| format!("failed to inspect '{}'", to.display()));
                    }
                }
            }
        }
    }

    let applied_count = upserted_paths.len() + deleted_paths.len();
    let summary = if applied_count == 0 {
        "No workspace changes to apply.".to_string()
    } else if !deleted_paths.is_empty() {
        format!(
            "Applied {applied_count} path(s) onto the project working tree. Resolve any conflicts there."
        )
    } else {
        format!(
            "Copied {applied_count} path(s) onto the project working tree. Resolve any conflicts there."
        )
    };

    Ok(ApplyBackReport {
        applied_count,
        upserted_paths,
        deleted_paths,
        summary,
    })
}

/// Remove an isolated workspace (git worktree + local branch, or CoW clone
/// directory) and its metadata directory. Best-effort on git errors so
/// session/channel deletion is never blocked by a moved/deleted repo.
pub fn cleanup_isolated_workspace(
    isolation_kind: IsolationKind,
    project_path: Option<&str>,
    workspace: &Path,
    meta_dir: &Path,
    branch_name: Option<&str>,
    owner_label: &str,
) {
    let is_git = isolation_kind == IsolationKind::GitWorktree
        || has_git_entry(workspace)
        || meta_dir.join(BASE_COMMIT_FILE).exists();

    if is_git {
        cleanup_git_worktree(project_path, workspace, meta_dir, branch_name, owner_label);
    }

    if meta_dir.exists()
        && let Err(err) = std::fs::remove_dir_all(meta_dir)
    {
        tracing::warn!(
            path = %meta_dir.display(),
            error = %err,
            "failed to remove isolated workspace dir for {owner_label}"
        );
    }
}

/// Best-effort git worktree removal + prune + local branch deletion.
pub fn cleanup_git_worktree(
    project_path: Option<&str>,
    workspace: &Path,
    meta_dir: &Path,
    branch_name: Option<&str>,
    owner_label: &str,
) {
    let is_worktree = has_git_entry(workspace) || meta_dir.join(BASE_COMMIT_FILE).exists();
    if !is_worktree {
        return;
    }

    let repo_dir: Option<PathBuf> = project_path
        .map(PathBuf::from)
        .filter(|path| has_git_entry(path))
        .or_else(|| resolve_git_repo_from_worktree(workspace));

    let Some(repo_dir) = repo_dir else {
        return;
    };

    if workspace.exists() {
        let remove = std::process::Command::new("git")
            .args([
                "worktree",
                "remove",
                "--force",
                &workspace.to_string_lossy(),
            ])
            .current_dir(&repo_dir)
            .output();
        match remove {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                tracing::warn!(
                    "git worktree remove failed for {owner_label}: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                let _ = std::fs::remove_dir_all(workspace);
                let _ = std::process::Command::new("git")
                    .args(["worktree", "prune"])
                    .current_dir(&repo_dir)
                    .output();
            }
            Err(err) => {
                tracing::warn!("git worktree remove error for {owner_label}: {err}");
            }
        }
    } else {
        let _ = std::process::Command::new("git")
            .args(["worktree", "prune"])
            .current_dir(&repo_dir)
            .output();
    }

    let Some(branch) = branch_name.map(str::trim).filter(|b| !b.is_empty()) else {
        return;
    };

    let has_branch = std::process::Command::new("git")
        .args([
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ])
        .current_dir(&repo_dir)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !has_branch {
        return;
    }

    let head_branch = std::process::Command::new("git")
        .args(["symbolic-ref", "--short", "-q", "HEAD"])
        .current_dir(&repo_dir)
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string());
    if head_branch.as_deref() == Some(branch) {
        return;
    }

    let del = std::process::Command::new("git")
        .args(["branch", "-D", branch])
        .current_dir(&repo_dir)
        .output();
    if let Ok(out) = del
        && !out.status.success()
    {
        tracing::warn!(
            "git branch -D {branch} failed for {owner_label}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

fn resolve_git_repo_from_worktree(workspace: &Path) -> Option<PathBuf> {
    if !workspace.exists() {
        return None;
    }
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .current_dir(workspace)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let common_dir = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    common_dir.parent().map(Path::to_path_buf)
}

fn parse_git_diff_name_status_z(
    bytes: &[u8],
    changes: &mut BTreeMap<PathBuf, DiffKind>,
) -> Result<()> {
    let mut parts = bytes.split(|&b| b == 0);
    while let Some(status_raw) = parts.next() {
        if status_raw.is_empty() {
            continue;
        }
        let status = std::str::from_utf8(status_raw).context("non-utf8 git diff status")?;
        if status.starts_with('R') {
            let Some(old_raw) = parts.next() else {
                break;
            };
            let Some(new_raw) = parts.next() else {
                break;
            };
            let old_path = PathBuf::from(std::str::from_utf8(old_raw)?);
            let new_path = PathBuf::from(std::str::from_utf8(new_raw)?);
            changes.insert(old_path, DiffKind::Deleted);
            changes.insert(new_path, DiffKind::Added);
        } else if status.starts_with('C') {
            let Some(_old_raw) = parts.next() else {
                break;
            };
            let Some(new_raw) = parts.next() else {
                break;
            };
            let new_path = PathBuf::from(std::str::from_utf8(new_raw)?);
            changes.insert(new_path, DiffKind::Added);
        } else {
            let Some(path_raw) = parts.next() else {
                break;
            };
            let path = PathBuf::from(std::str::from_utf8(path_raw)?);
            if status.starts_with('D') {
                changes.insert(path, DiffKind::Deleted);
            } else if status.starts_with('A') {
                changes.insert(path, DiffKind::Added);
            } else {
                changes.insert(path, DiffKind::Modified);
            }
        }
    }
    Ok(())
}

fn parse_git_status_porcelain_z(
    bytes: &[u8],
    changes: &mut BTreeMap<PathBuf, DiffKind>,
) -> Result<()> {
    let mut parts = bytes.split(|&b| b == 0);
    while let Some(entry) = parts.next() {
        if entry.is_empty() {
            continue;
        }
        if entry.len() < 4 || entry[2] != b' ' {
            continue;
        }
        let x = entry[0] as char;
        let y = entry[1] as char;
        let path1 = PathBuf::from(std::str::from_utf8(&entry[3..])?);
        if x == 'R' || x == 'C' {
            let Some(old_raw) = parts.next() else {
                break;
            };
            let old_path = PathBuf::from(std::str::from_utf8(old_raw)?);
            if x == 'R' {
                changes.insert(old_path, DiffKind::Deleted);
            }
            if y == 'D' {
                changes.insert(path1, DiffKind::Deleted);
            } else {
                changes.insert(path1, DiffKind::Added);
            }
        } else {
            if path1 == Path::new(".git") {
                continue;
            }
            if y == 'D' || (x == 'D' && y == ' ') {
                changes.insert(path1, DiffKind::Deleted);
            } else if x == '?' || x == 'A' {
                changes.entry(path1).or_insert(DiffKind::Added);
            } else {
                changes.insert(path1, DiffKind::Modified);
            }
        }
    }
    Ok(())
}

/// Resolve a relative path under `root`, rejecting path traversal (`..`),
/// absolute paths, and symlinks that escape `root`.
pub fn resolve_workspace_child(root: &Path, relative_path: &str) -> Result<PathBuf> {
    let relative = relative_path.trim();
    if relative.is_empty()
        || Path::new(relative).is_absolute()
        || relative.split(['/', '\\']).any(|part| part == "..")
    {
        bail!("invalid workspace path");
    }
    let path = Path::new(relative);
    let mut joined = root.to_path_buf();
    let canonical_root = std::fs::canonicalize(root).ok();
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                joined.push(part);
                match std::fs::symlink_metadata(&joined) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        let Some(ref canon_root) = canonical_root else {
                            bail!("symlink escapes workspace: '{}'", joined.display());
                        };
                        let resolved = std::fs::canonicalize(&joined).with_context(|| {
                            format!("symlink escapes workspace: '{}'", joined.display())
                        })?;
                        if !resolved.starts_with(canon_root) {
                            bail!("symlink escapes workspace: '{}'", joined.display());
                        }
                    }
                    Ok(_) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("invalid workspace path");
            }
        }
    }
    Ok(joined)
}

fn ensure_no_symlink_escape(root: &Path, canonical_root: &Path, path: &Path) -> Result<()> {
    let Ok(relative) = path.strip_prefix(root) else {
        return Ok(());
    };
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            continue;
        };
        current.push(part);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let resolved = std::fs::canonicalize(&current).with_context(|| {
                    format!("symlink escapes workspace: '{}'", current.display())
                })?;
                if !resolved.starts_with(canonical_root) {
                    bail!("symlink escapes workspace: '{}'", current.display());
                }
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

/// Recursively copy a directory while rejecting symlinks that escape the source
/// or destination roots.
pub fn copy_dir_all(from: &Path, to: &Path) -> Result<()> {
    let canonical_from = std::fs::canonicalize(from).with_context(|| {
        format!(
            "failed to canonicalize source directory '{}'",
            from.display()
        )
    })?;
    ensure_no_symlink_escape(from, &canonical_from, from)?;
    if let Ok(meta) = std::fs::symlink_metadata(to)
        && meta.file_type().is_symlink()
    {
        bail!("refusing to copy into symlink '{}'", to.display());
    }
    std::fs::create_dir_all(to)?;
    let canonical_to = std::fs::canonicalize(to)
        .with_context(|| format!("failed to canonicalize target directory '{}'", to.display()))?;
    copy_dir_all_inner(&canonical_from, from, &canonical_to, to)
}

fn copy_dir_all_inner(
    canonical_from_root: &Path,
    from: &Path,
    canonical_to_root: &Path,
    to: &Path,
) -> Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let source_path = entry.path();
        let meta = std::fs::symlink_metadata(&source_path)?;
        if meta.file_type().is_symlink() {
            let resolved = std::fs::canonicalize(&source_path).with_context(|| {
                format!("symlink escapes workspace: '{}'", source_path.display())
            })?;
            if !resolved.starts_with(canonical_from_root) {
                bail!("symlink escapes workspace: '{}'", source_path.display());
            }
            if resolved.is_dir() {
                bail!(
                    "symlinked directory escapes safety check: '{}'",
                    source_path.display()
                );
            }
        }
        let target = to.join(entry.file_name());
        if let Ok(target_meta) = std::fs::symlink_metadata(&target)
            && target_meta.file_type().is_symlink()
        {
            let resolved = std::fs::canonicalize(&target).with_context(|| {
                format!(
                    "destination symlink escapes workspace: '{}'",
                    target.display()
                )
            })?;
            if !resolved.starts_with(canonical_to_root) {
                bail!(
                    "destination symlink escapes workspace: '{}'",
                    target.display()
                );
            }
        }
        if meta.file_type().is_dir() {
            std::fs::create_dir_all(&target)?;
            copy_dir_all_inner(
                canonical_from_root,
                &source_path,
                canonical_to_root,
                &target,
            )?;
        } else {
            std::fs::copy(&source_path, &target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn git_worktree_lifecycle_diff_apply_back_and_cleanup() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init"]);
        run_git(&repo, &["config", "user.name", "Test"]);
        run_git(&repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("keep.txt"), "keep\n").unwrap();
        std::fs::write(repo.join("edit.txt"), "v1\n").unwrap();
        std::fs::write(repo.join("remove.txt"), "bye\n").unwrap();
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "initial"]);

        let meta_dir = temp.path().join("meta");
        let ws_dir = meta_dir.join("workspace");
        let prov = provision_isolated_workspace(&repo, &meta_dir, &ws_dir, "chat", "12345678-aaaa")
            .expect("provision git worktree");

        assert_eq!(prov.isolation_kind, IsolationKind::GitWorktree);
        assert_eq!(prov.branch.as_deref(), Some("chat/12345678"));
        assert!(prov.base_commit.is_some());

        // Clean worktree has zero diffs.
        let clean = list_workspace_changes(
            prov.isolation_kind,
            &ws_dir,
            &meta_dir,
            prov.base_commit.as_deref(),
        )
        .expect("list clean");
        assert!(clean.is_empty());

        // Make both committed and uncommitted mutations inside the worktree.
        std::fs::write(ws_dir.join("edit.txt"), "v2\n").unwrap();
        std::fs::write(ws_dir.join("committed_new.txt"), "new\n").unwrap();
        run_git(&ws_dir, &["rm", "remove.txt"]);
        run_git(&ws_dir, &["add", "."]);
        run_git(&ws_dir, &["commit", "-m", "worktree commit"]);
        std::fs::write(ws_dir.join("untracked.txt"), "draft\n").unwrap();

        let diffs = list_workspace_changes(
            prov.isolation_kind,
            &ws_dir,
            &meta_dir,
            prov.base_commit.as_deref(),
        )
        .expect("list diffs");
        let by_path: BTreeMap<String, WorkspaceDiffStatus> = diffs
            .iter()
            .map(|d| (d.relative_path.clone(), d.status))
            .collect();
        assert_eq!(
            by_path.get("edit.txt"),
            Some(&WorkspaceDiffStatus::Modified)
        );
        assert_eq!(
            by_path.get("committed_new.txt"),
            Some(&WorkspaceDiffStatus::Added)
        );
        assert_eq!(
            by_path.get("untracked.txt"),
            Some(&WorkspaceDiffStatus::Added)
        );
        assert_eq!(
            by_path.get("remove.txt"),
            Some(&WorkspaceDiffStatus::Deleted)
        );

        // Main repo is untouched before Apply Back.
        assert_eq!(
            std::fs::read_to_string(repo.join("edit.txt")).unwrap(),
            "v1\n"
        );
        assert!(repo.join("remove.txt").exists());
        assert!(!repo.join("committed_new.txt").exists());

        let report = apply_workspace_changes_back(
            prov.isolation_kind,
            &ws_dir,
            &meta_dir,
            &repo,
            prov.base_commit.as_deref(),
        )
        .expect("apply back");
        assert_eq!(report.applied_count, 4);
        assert_eq!(
            std::fs::read_to_string(repo.join("edit.txt")).unwrap(),
            "v2\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("committed_new.txt")).unwrap(),
            "new\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("untracked.txt")).unwrap(),
            "draft\n"
        );
        assert!(!repo.join("remove.txt").exists());

        // Cleanup removes worktree, branch, and metadata dir.
        cleanup_isolated_workspace(
            prov.isolation_kind,
            Some(repo.to_str().unwrap()),
            &ws_dir,
            &meta_dir,
            prov.branch.as_deref(),
            "test-session",
        );
        assert!(!meta_dir.exists());
        let branch_exists = std::process::Command::new("git")
            .args([
                "show-ref",
                "--verify",
                "--quiet",
                "refs/heads/chat/12345678",
            ])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success();
        assert!(!branch_exists, "branch must be deleted on cleanup");
    }

    #[test]
    fn non_git_cow_clone_lifecycle_diff_apply_back_and_cleanup() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path().join("notes_project");
        std::fs::create_dir_all(project.join("sub")).unwrap();
        std::fs::create_dir_all(project.join("node_modules/pkg")).unwrap();
        std::fs::write(project.join("README.md"), "hello\n").unwrap();
        std::fs::write(project.join("sub/data.txt"), "orig\n").unwrap();
        std::fs::write(project.join("old.txt"), "obsolete\n").unwrap();
        std::fs::write(project.join("node_modules/pkg/index.js"), "ignored").unwrap();

        let meta_dir = temp.path().join("cow_meta");
        let ws_dir = meta_dir.join("workspace");
        let prov = provision_isolated_workspace(&project, &meta_dir, &ws_dir, "chat", "abcdefgh")
            .expect("provision cow clone");

        assert_eq!(prov.isolation_kind, IsolationKind::CowClone);
        assert!(prov.branch.is_none());
        assert!(ws_dir.join("README.md").is_file());
        assert!(
            !ws_dir.join("node_modules").exists(),
            "ignored dirs skipped"
        );

        // Clean clone reports zero changes.
        let clean = list_workspace_changes(prov.isolation_kind, &ws_dir, &meta_dir, None)
            .expect("clean cow diffs");
        assert!(clean.is_empty());

        // Mutate isolated CoW workspace: modify, add, delete.
        std::fs::write(ws_dir.join("sub/data.txt"), "updated\n").unwrap();
        std::fs::write(ws_dir.join("report.md"), "# Report\n").unwrap();
        std::fs::remove_file(ws_dir.join("old.txt")).unwrap();

        let diffs = list_workspace_changes(prov.isolation_kind, &ws_dir, &meta_dir, None)
            .expect("cow diffs");
        let by_path: BTreeMap<String, WorkspaceDiffStatus> = diffs
            .iter()
            .map(|d| (d.relative_path.clone(), d.status))
            .collect();
        assert_eq!(by_path.len(), 3);
        assert_eq!(
            by_path.get("sub/data.txt"),
            Some(&WorkspaceDiffStatus::Modified)
        );
        assert_eq!(by_path.get("report.md"), Some(&WorkspaceDiffStatus::Added));
        assert_eq!(by_path.get("old.txt"), Some(&WorkspaceDiffStatus::Deleted));

        // Original project still untouched.
        assert_eq!(
            std::fs::read_to_string(project.join("sub/data.txt")).unwrap(),
            "orig\n"
        );
        assert!(project.join("old.txt").exists());

        // Apply back onto non-Git project.
        let report =
            apply_workspace_changes_back(prov.isolation_kind, &ws_dir, &meta_dir, &project, None)
                .expect("apply back cow");
        assert_eq!(report.applied_count, 3);
        assert_eq!(
            std::fs::read_to_string(project.join("sub/data.txt")).unwrap(),
            "updated\n"
        );
        assert_eq!(
            std::fs::read_to_string(project.join("report.md")).unwrap(),
            "# Report\n"
        );
        assert!(!project.join("old.txt").exists());

        cleanup_isolated_workspace(
            prov.isolation_kind,
            Some(project.to_str().unwrap()),
            &ws_dir,
            &meta_dir,
            None,
            "cow-session",
        );
        assert!(!meta_dir.exists());
    }

    #[test]
    fn empty_git_repo_without_head_falls_back_to_cow_clone() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo = temp.path().join("empty_git");
        std::fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init"]);
        std::fs::write(repo.join("draft.md"), "wip\n").unwrap();

        let meta_dir = temp.path().join("meta");
        let ws_dir = meta_dir.join("workspace");
        let prov = provision_isolated_workspace(&repo, &meta_dir, &ws_dir, "chat", "emptygit")
            .expect("fallback cow clone");
        assert_eq!(prov.isolation_kind, IsolationKind::CowClone);
        assert_eq!(
            std::fs::read_to_string(ws_dir.join("draft.md")).unwrap(),
            "wip\n"
        );
    }

    #[test]
    fn oversized_non_git_project_respects_safety_cap() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path().join("big");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("a.txt"), "12345").unwrap();
        std::fs::write(project.join("b.txt"), "67890").unwrap();

        let meta_dir = temp.path().join("meta");
        let ws_dir = meta_dir.join("workspace");
        let err = provision_isolated_workspace_with_limits(
            &project, &meta_dir, &ws_dir, "chat", "toobig", 1, 1024,
        )
        .expect_err("must reject exceeding file cap");
        assert!(err.to_string().contains("exceeds isolated snapshot limit"));
    }

    #[test]
    fn resolve_workspace_child_rejects_traversal() {
        let temp = tempfile::tempdir().expect("tempdir");
        assert!(resolve_workspace_child(temp.path(), "../escape.txt").is_err());
        assert!(resolve_workspace_child(temp.path(), "/etc/passwd").is_err());
        assert!(resolve_workspace_child(temp.path(), "").is_err());
        let ok = resolve_workspace_child(temp.path(), "sub/file.txt").expect("valid child");
        assert_eq!(ok, temp.path().join("sub/file.txt"));
    }
}
