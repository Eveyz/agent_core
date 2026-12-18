use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};

use super::Tool;

const MAX_GREP_FILE_BYTES: u64 = 2 * 1_048_576;
const BINARY_PROBE_BYTES: usize = 8192;
const MAX_DISPLAY_LINE_CHARS: usize = 500;
const MAX_PARALLEL_WORKERS: usize = 8;

const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".venv",
    "venv",
    "dist",
    "build",
    "__pycache__",
    ".next",
];

const GITIGNORE_MATCH_OPTS: glob::MatchOptions = glob::MatchOptions {
    case_sensitive: true,
    require_literal_separator: true,
    require_literal_leading_dot: false,
};

/// Shared workspace traversal filter for `grep` and `glob`: skips noisy build
/// / dependency / hidden directories (while keeping `.github`) and honors
/// root `.gitignore` patterns using `glob::Pattern`.
///
/// Pre-canonicalizes the walk root **once** in [`WorkspaceFilter::for_root`] so
/// per-entry [`is_ignored`](WorkspaceFilter::is_ignored) checks require **zero**
/// filesystem syscalls (`canonicalize`/`lstat`) during traversal.
pub(crate) struct WorkspaceFilter {
    /// Original (un-canonicalized) walk root so `entry.path().strip_prefix(&walk_root)`
    /// works in O(1) without syscalls even when the root traverses a symlink
    /// (e.g. macOS `/var` -> `/private/var`).
    walk_root: PathBuf,
    /// Canonical path to the `.gitignore` root directory.
    gitignore_root: PathBuf,
    /// Pre-normalized relative path from `gitignore_root` to `walk_root`
    /// (empty when `walk_root == gitignore_root`).
    walk_root_prefix: String,
    rules: Vec<IgnoreRule>,
    /// True if any rule contains a path separator (`/`). When false, matching
    /// only inspects `file_name` with zero relative-path String allocations.
    has_slash_rules: bool,
}

struct IgnoreRule {
    negated: bool,
    dir_only: bool,
    has_slash: bool,
    pattern: glob::Pattern,
    stripped_star_star: Option<glob::Pattern>,
}

impl WorkspaceFilter {
    pub(crate) fn for_root(search_root: &Path) -> Self {
        let start_dir = if search_root.is_file() {
            search_root.parent().unwrap_or(search_root)
        } else {
            search_root
        };
        let walk_root = start_dir.to_path_buf();
        let abs_start =
            std::fs::canonicalize(start_dir).unwrap_or_else(|_| start_dir.to_path_buf());

        let mut gitignore_root = abs_start.clone();
        let mut rules = Vec::new();

        // Check search root first; if absent, walk up to the enclosing `.git` root.
        let mut cur: Option<&Path> = Some(abs_start.as_path());
        while let Some(dir) = cur {
            let gi = dir.join(".gitignore");
            if gi.is_file() {
                gitignore_root = dir.to_path_buf();
                if let Ok(content) = std::fs::read_to_string(&gi) {
                    rules = parse_gitignore(&content);
                }
                break;
            }
            if dir.join(".git").exists() {
                break;
            }
            cur = dir.parent();
        }

        let walk_root_prefix = abs_start
            .strip_prefix(&gitignore_root)
            .ok()
            .map(normalize_rel_path)
            .unwrap_or_default();
        let has_slash_rules = rules.iter().any(|r| r.has_slash);

        Self {
            walk_root,
            gitignore_root,
            walk_root_prefix,
            rules,
            has_slash_rules,
        }
    }

    #[inline]
    pub(crate) fn should_skip_name(name: &str) -> bool {
        if name.starts_with('.') {
            return name != ".github";
        }
        matches!(
            name,
            "node_modules" | "target" | "venv" | "dist" | "build" | "__pycache__"
        ) || SKIP_DIRS.contains(&name)
    }

    /// Zero-syscall ignore check using pre-extracted `file_name` and pre-canonicalized
    /// root prefix.
    pub(crate) fn is_ignored_entry(&self, path: &Path, file_name: &str, is_dir: bool) -> bool {
        if self.rules.is_empty() {
            return false;
        }

        // Fast path: when no `.gitignore` rule contains `/`, only match `file_name`
        // with zero path-stripping or String allocations.
        if !self.has_slash_rules {
            let mut ignored = false;
            for rule in &self.rules {
                if rule.dir_only && !is_dir {
                    continue;
                }
                if rule.pattern.matches_with(file_name, GITIGNORE_MATCH_OPTS) {
                    ignored = !rule.negated;
                }
            }
            return ignored;
        }

        let rel_buf: String = if let Ok(rel_under_walk) = path.strip_prefix(&self.walk_root) {
            let sub = normalize_rel_path(rel_under_walk);
            if sub.is_empty() {
                return false;
            }
            if self.walk_root_prefix.is_empty() {
                sub
            } else {
                format!("{}/{sub}", self.walk_root_prefix)
            }
        } else if let Ok(rel) = path.strip_prefix(&self.gitignore_root) {
            let sub = normalize_rel_path(rel);
            if sub.is_empty() {
                return false;
            }
            sub
        } else {
            return false;
        };

        let mut ignored = false;
        for rule in &self.rules {
            if rule.dir_only && !is_dir {
                continue;
            }
            let matched = if !rule.has_slash {
                rule.pattern.matches_with(file_name, GITIGNORE_MATCH_OPTS)
            } else {
                rule.pattern.matches_with(&rel_buf, GITIGNORE_MATCH_OPTS)
                    || rule
                        .stripped_star_star
                        .as_ref()
                        .is_some_and(|p| p.matches_with(&rel_buf, GITIGNORE_MATCH_OPTS))
            };
            if matched {
                ignored = !rule.negated;
            }
        }
        ignored
    }
}

#[inline]
fn normalize_rel_path(rel: &Path) -> String {
    let s = rel.to_string_lossy();
    if cfg!(windows) && s.contains('\\') {
        s.replace('\\', "/")
    } else {
        s.into_owned()
    }
}

fn parse_gitignore(content: &str) -> Vec<IgnoreRule> {
    let mut rules = Vec::new();
    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (negated, mut pat) = if let Some(rest) = line.strip_prefix('!') {
            (true, rest)
        } else {
            (false, line)
        };
        let dir_only = pat.ends_with('/');
        pat = pat.trim_end_matches('/');
        let has_slash = pat.contains('/');
        let pat = pat.strip_prefix('/').unwrap_or(pat);
        if pat.is_empty() {
            continue;
        }
        let Ok(compiled) = glob::Pattern::new(pat) else {
            continue;
        };
        let stripped_star_star = pat
            .strip_prefix("**/")
            .and_then(|s| glob::Pattern::new(s).ok());
        rules.push(IgnoreRule {
            negated,
            dir_only,
            has_slash,
            pattern: compiled,
            stripped_star_star,
        });
    }
    rules
}

pub struct GrepTool;

#[async_trait]
impl Tool for GrepTool {
    fn name(&self) -> &str {
        "grep"
    }

    fn description(&self) -> &str {
        "Search file contents using regex pattern. Returns matching lines with file paths and line numbers. Similar to 'grep -rn'."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "The regex pattern to search for"
                },
                "path": {
                    "type": "string",
                    "description": "The directory or file path to search in (default: current directory)"
                },
                "include": {
                    "type": "string",
                    "description": "File extension filter, e.g. '*.rs' or '*.py'"
                },
                "case_insensitive": {
                    "type": "boolean",
                    "description": "Perform case-insensitive regex matching (default: false)"
                },
                "max_results": {
                    "type": "integer",
                    "description": "Maximum number of results to return (default: 50)"
                }
            },
            "required": ["pattern"]
        })
    }

    fn has_static_schema(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let pattern = args["pattern"]
            .as_str()
            .context("missing 'pattern'")?
            .to_string();
        let path = args["path"].as_str().unwrap_or(".").to_string();
        let working_dir = args
            .get("_working_dir")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let include = args["include"].as_str().map(str::to_string);
        let case_insensitive = args
            .get("case_insensitive")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let max_results = args["max_results"].as_u64().unwrap_or(50) as usize;

        // Validate patterns before spawning blocking work so syntax errors return cleanly.
        let line_regex = regex::RegexBuilder::new(&pattern)
            .case_insensitive(case_insensitive)
            .build()
            .with_context(|| format!("invalid regex pattern: {pattern}"))?;

        // Whole-buffer SIMD prefilter regex (multi_line + crlf) skips non-matching
        // files and jumps directly to matching byte offsets instead of running the
        // regex engine on every line. Bypassed only for `\A`/`\z`/`\Z` anchors whose
        // per-line meaning differs from whole-buffer anchors.
        let prefilter_regex =
            if !pattern.contains("\\A") && !pattern.contains("\\z") && !pattern.contains("\\Z") {
                regex::RegexBuilder::new(&pattern)
                    .case_insensitive(case_insensitive)
                    .multi_line(true)
                    .crlf(true)
                    .build()
                    .ok()
            } else {
                None
            };

        let include_pattern = match include {
            Some(ref ext_filter) => Some(
                glob::Pattern::new(ext_filter)
                    .with_context(|| format!("invalid include pattern: {ext_filter}"))?,
            ),
            None => None,
        };

        tokio::task::spawn_blocking(move || -> Result<String> {
            let search_root =
                crate::paths::resolve_tool_path(&path, None, None, working_dir.as_deref());
            let meta = std::fs::metadata(&search_root).ok();

            let (mut matches, truncated) = match meta {
                Some(m) if m.is_file() => {
                    let mut buf = Vec::with_capacity(64 * 1024);
                    let mut out = Vec::new();
                    let mut trunc = false;
                    let include_ok = match include_pattern.as_ref() {
                        Some(pat) => search_root
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_none_or(|name| pat.matches(name)),
                        None => true,
                    };
                    if include_ok {
                        scan_file_into(
                            &search_root,
                            &line_regex,
                            prefilter_regex.as_ref(),
                            &mut buf,
                            max_results,
                            &mut out,
                            &mut trunc,
                        );
                    }
                    (out, trunc)
                }
                Some(m) if m.is_dir() => {
                    let filter = WorkspaceFilter::for_root(&search_root);
                    search_dir_parallel(
                        &search_root,
                        &line_regex,
                        prefilter_regex.as_ref(),
                        include_pattern.as_ref(),
                        &filter,
                        max_results,
                    )?
                }
                _ => (Vec::new(), false),
            };

            if matches.is_empty() {
                return Ok("No matches found.".to_string());
            }

            // Deterministic ordering across parallel worker threads.
            matches.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

            let mut out = String::with_capacity(matches.len() * 96);
            for (idx, (_, _, line)) in matches.into_iter().enumerate() {
                if idx > 0 {
                    out.push('\n');
                }
                out.push_str(&line);
            }
            if truncated {
                out.push_str(&format!(
                    "\n[... truncated at {max_results} matches; narrow your pattern or path]"
                ));
            }
            Ok(out)
        })
        .await?
    }
}

struct DirQueue {
    dirs: Vec<PathBuf>,
    in_flight: usize,
}

struct SharedResults {
    items: Vec<(PathBuf, usize, String)>,
    truncated: bool,
}

/// Multi-threaded directory traversal + SIMD file scanning using `std::thread::scope`.
/// Early-terminates all workers as soon as `max_results` is exceeded.
fn search_dir_parallel(
    root: &Path,
    line_regex: &regex::Regex,
    prefilter_regex: Option<&regex::Regex>,
    include: Option<&glob::Pattern>,
    filter: &WorkspaceFilter,
    max_results: usize,
) -> Result<(Vec<(PathBuf, usize, String)>, bool)> {
    // Seed the top-level directory immediately on the calling thread so tiny
    // single-directory searches avoid spawning worker threads completely.
    let mut initial_dirs = Vec::new();
    let mut initial_files = Vec::new();
    let entries = std::fs::read_dir(root)
        .with_context(|| format!("failed to read dir: {}", root.display()))?;

    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if WorkspaceFilter::should_skip_name(&name_str) {
            continue;
        }
        let entry_path = entry.path();
        let is_dir = file_type.is_dir();
        if !is_dir {
            if !file_type.is_file() {
                continue;
            }
            // Cheap include extension check BEFORE gitignore rules.
            if let Some(pat) = include
                && !pat.matches(&name_str)
            {
                continue;
            }
        }
        if filter.is_ignored_entry(&entry_path, &name_str, is_dir) {
            continue;
        }
        if is_dir {
            initial_dirs.push(entry_path);
        } else {
            initial_files.push(entry_path);
        }
    }

    // Fast path for tiny flat directories: no thread spawn overhead.
    if initial_dirs.is_empty() && initial_files.len() < 16 {
        let mut buf = Vec::with_capacity(64 * 1024);
        let mut results = Vec::new();
        let mut truncated = false;
        for file_path in initial_files {
            if truncated {
                break;
            }
            scan_file_into(
                &file_path,
                line_regex,
                prefilter_regex,
                &mut buf,
                max_results,
                &mut results,
                &mut truncated,
            );
        }
        return Ok((results, truncated));
    }

    let worker_count = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, MAX_PARALLEL_WORKERS))
        .unwrap_or(4);

    let queue = Mutex::new(DirQueue {
        dirs: initial_dirs,
        in_flight: 0,
    });
    let file_queue = Mutex::new(initial_files);
    let cvar = Condvar::new();
    let stop = AtomicBool::new(false);
    let shared_results = Mutex::new(SharedResults {
        items: Vec::with_capacity(max_results.min(256)),
        truncated: false,
    });

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| {
                let mut read_buf = Vec::with_capacity(64 * 1024);
                let mut local_hits = Vec::new();

                // First drain top-level files in parallel.
                loop {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    let next_file = { file_queue.lock().unwrap().pop() };
                    let Some(file_path) = next_file else {
                        break;
                    };
                    let mut local_trunc = false;
                    local_hits.clear();
                    scan_file_into(
                        &file_path,
                        line_regex,
                        prefilter_regex,
                        &mut read_buf,
                        max_results.saturating_add(1),
                        &mut local_hits,
                        &mut local_trunc,
                    );
                    if (!local_hits.is_empty() || local_trunc)
                        && merge_hits(
                            &shared_results,
                            &mut local_hits,
                            local_trunc,
                            max_results,
                            &stop,
                        )
                    {
                        let _g = queue.lock().unwrap();
                        cvar.notify_all();
                        return;
                    }
                }

                // Then work-steal directories and scan their files inline.
                loop {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    let dir = {
                        let mut q = queue.lock().unwrap();
                        loop {
                            if stop.load(Ordering::Acquire) {
                                return;
                            }
                            if let Some(d) = q.dirs.pop() {
                                q.in_flight += 1;
                                break d;
                            }
                            if q.in_flight == 0 {
                                return;
                            }
                            q = cvar.wait(q).unwrap();
                        }
                    };

                    let mut subdirs = Vec::new();
                    let mut files = Vec::new();
                    if let Ok(read_dir) = std::fs::read_dir(&dir) {
                        for entry in read_dir.flatten() {
                            if stop.load(Ordering::Acquire) {
                                break;
                            }
                            let Ok(file_type) = entry.file_type() else {
                                continue;
                            };
                            if file_type.is_symlink() {
                                continue;
                            }
                            let name = entry.file_name();
                            let name_str = name.to_string_lossy();
                            if WorkspaceFilter::should_skip_name(&name_str) {
                                continue;
                            }
                            let entry_path = entry.path();
                            let is_dir = file_type.is_dir();
                            if !is_dir {
                                if !file_type.is_file() {
                                    continue;
                                }
                                if let Some(pat) = include
                                    && !pat.matches(&name_str)
                                {
                                    continue;
                                }
                            }
                            if filter.is_ignored_entry(&entry_path, &name_str, is_dir) {
                                continue;
                            }
                            if is_dir {
                                subdirs.push(entry_path);
                            } else {
                                files.push(entry_path);
                            }
                        }
                    }

                    // Publish discovered subdirs immediately so idle workers can grab them
                    // while this worker scans the files in `dir`.
                    if !subdirs.is_empty() {
                        let mut q = queue.lock().unwrap();
                        q.dirs.extend(subdirs);
                        cvar.notify_all();
                    }

                    for file_path in files {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        let mut local_trunc = false;
                        local_hits.clear();
                        scan_file_into(
                            &file_path,
                            line_regex,
                            prefilter_regex,
                            &mut read_buf,
                            max_results.saturating_add(1),
                            &mut local_hits,
                            &mut local_trunc,
                        );
                        if (!local_hits.is_empty() || local_trunc)
                            && merge_hits(
                                &shared_results,
                                &mut local_hits,
                                local_trunc,
                                max_results,
                                &stop,
                            )
                        {
                            let _g = queue.lock().unwrap();
                            cvar.notify_all();
                            break;
                        }
                    }

                    let mut q = queue.lock().unwrap();
                    q.in_flight -= 1;
                    if q.dirs.is_empty() && q.in_flight == 0 {
                        cvar.notify_all();
                    }
                }
            });
        }
    });

    let res = shared_results.into_inner().unwrap();
    Ok((res.items, res.truncated))
}

fn merge_hits(
    shared: &Mutex<SharedResults>,
    local_hits: &mut Vec<(PathBuf, usize, String)>,
    local_trunc: bool,
    max_results: usize,
    stop: &AtomicBool,
) -> bool {
    let mut guard = shared.lock().unwrap();
    for item in local_hits.drain(..) {
        if guard.items.len() >= max_results {
            guard.truncated = true;
            stop.store(true, Ordering::Release);
            return true;
        }
        guard.items.push(item);
    }
    if local_trunc {
        guard.truncated = true;
        stop.store(true, Ordering::Release);
        return true;
    }
    false
}

/// Open, size-check, binary-probe, and SIMD-scan a single file using a reusable
/// worker buffer (`read_buf`) to avoid per-file heap churn.
fn scan_file_into(
    path: &Path,
    line_regex: &regex::Regex,
    prefilter_regex: Option<&regex::Regex>,
    read_buf: &mut Vec<u8>,
    max_results: usize,
    results: &mut Vec<(PathBuf, usize, String)>,
    truncated: &mut bool,
) {
    let Ok(mut file) = std::fs::File::open(path) else {
        return;
    };
    let Ok(meta) = file.metadata() else {
        return;
    };
    let file_len = meta.len();
    if file_len == 0 || file_len > MAX_GREP_FILE_BYTES {
        return;
    }

    // Probe the first 8 KB before reading the rest so large binary files are
    // rejected after a single 8 KB read instead of reading up to 2 MB.
    let probe_cap = (file_len as usize).min(BINARY_PROBE_BYTES);
    read_buf.clear();
    read_buf.resize(probe_cap, 0);
    let mut probe_read = 0usize;
    while probe_read < probe_cap {
        match file.read(&mut read_buf[probe_read..probe_cap]) {
            Ok(0) => break,
            Ok(n) => probe_read += n,
            Err(_) => return,
        }
    }
    read_buf.truncate(probe_read);
    if read_buf.contains(&0u8) {
        return;
    }

    if (file_len as usize) > probe_read {
        read_buf.reserve((file_len as usize).saturating_sub(probe_read));
        if file.read_to_end(read_buf).is_err() {
            return;
        }
    }

    let Ok(content) = std::str::from_utf8(read_buf) else {
        return;
    };

    if let Some(prefilter) = prefilter_regex {
        let Some(first) = prefilter.find(content) else {
            return;
        };

        let bytes = content.as_bytes();
        let mut line_num = 1usize;
        let mut counted_up_to = 0usize;
        let mut search_from = first.start();

        while let Some(m) = prefilter.find_at(content, search_from) {
            let match_start = m.start();
            // Advance line counter incrementally over the gap since last match.
            line_num += count_newlines(&bytes[counted_up_to..match_start]);
            let line_start = match bytes[..match_start].iter().rposition(|&b| b == b'\n') {
                Some(nl) => nl + 1,
                None => 0,
            };
            let line_end_raw = match bytes[match_start..].iter().position(|&b| b == b'\n') {
                Some(rel) => match_start + rel,
                None => bytes.len(),
            };
            let line_end = if line_end_raw > line_start && bytes[line_end_raw - 1] == b'\r' {
                line_end_raw - 1
            } else {
                line_end_raw
            };
            let line = &content[line_start..line_end];

            if line_regex.is_match(line) {
                if results.len() >= max_results {
                    *truncated = true;
                    return;
                }
                push_match(path, line_num, line, results);
            }

            if line_end_raw >= bytes.len() {
                break;
            }
            counted_up_to = line_end_raw + 1;
            line_num += 1;
            search_from = counted_up_to;
        }
    } else {
        for (idx, line) in content.lines().enumerate() {
            if line_regex.is_match(line) {
                if results.len() >= max_results {
                    *truncated = true;
                    return;
                }
                push_match(path, idx + 1, line, results);
            }
        }
    }
}

#[inline]
fn count_newlines(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| b == b'\n').count()
}

fn push_match(
    path: &Path,
    line_num: usize,
    line: &str,
    results: &mut Vec<(PathBuf, usize, String)>,
) {
    let trimmed = line.trim();
    let display_line = if trimmed.len() > MAX_DISPLAY_LINE_CHARS
        && trimmed.chars().count() > MAX_DISPLAY_LINE_CHARS
    {
        let end_byte = trimmed
            .char_indices()
            .nth(MAX_DISPLAY_LINE_CHARS)
            .map(|(idx, _)| idx)
            .unwrap_or(trimmed.len());
        format!("{}...", &trimmed[..end_byte])
    } else {
        trimmed.to_string()
    };
    results.push((
        path.to_path_buf(),
        line_num,
        format!("{}:{}: {}", path.display(), line_num, display_line),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn setup_fixture() -> PathBuf {
        // Use a per-test unique subdir with a process-local counter to avoid
        // races between parallel tests sharing /tmp.
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "grep_tool_tests_{}",
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let sub = dir.join("src");
        std::fs::create_dir_all(&sub).unwrap();

        std::fs::write(sub.join("a.rs"), "fn alpha() {}\nfn beta() {}\n").unwrap();
        std::fs::write(sub.join("b.rs"), "const GAMMA: u32 = 1;\n").unwrap();
        std::fs::write(dir.join("notes.md"), "# Alpha notes\nbeta mentions\n").unwrap();

        // hidden dir + file should be skipped
        let hid = dir.join(".hidden");
        std::fs::create_dir_all(&hid).unwrap();
        std::fs::write(hid.join("secret.rs"), "ALPHA\n").unwrap();

        dir
    }

    #[tokio::test]
    async fn test_grep_matches_pattern_in_files() {
        let dir = setup_fixture();
        let out = GrepTool
            .execute(json!({
                "pattern": "alpha",
                "path": dir.to_string_lossy(),
                "include": "*.rs"
            }))
            .await
            .unwrap();
        assert!(out.contains("a.rs"), "out = {out}");
        assert!(out.contains("fn alpha"));
        assert!(!out.contains("notes.md"));
    }

    #[tokio::test]
    async fn test_grep_no_matches_returns_message() {
        let dir = setup_fixture();
        let out = GrepTool
            .execute(json!({
                "pattern": "definitely_not_present_xyz123",
                "path": dir.to_string_lossy()
            }))
            .await
            .unwrap();
        assert_eq!(out, "No matches found.");
    }

    #[tokio::test]
    async fn test_grep_skips_hidden_directories() {
        let dir = setup_fixture();
        let out = GrepTool
            .execute(json!({
                "pattern": "ALPHA",
                "path": dir.to_string_lossy()
            }))
            .await
            .unwrap();
        assert!(
            !out.contains("secret.rs"),
            "files in hidden dirs should be skipped: {out}"
        );
    }

    #[tokio::test]
    async fn test_grep_invalid_pattern_errors() {
        let dir = setup_fixture();
        let res = GrepTool
            .execute(json!({
                "pattern": "(",  // invalid regex
                "path": dir.to_string_lossy()
            }))
            .await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn test_grep_invalid_include_pattern_errors_not_silently_matches_all() {
        let dir = setup_fixture();
        let res = GrepTool
            .execute(json!({
                "pattern": "alpha",
                "path": dir.to_string_lossy(),
                "include": "[bad"
            }))
            .await;
        assert!(
            res.is_err(),
            "invalid include pattern should error, not silently match all"
        );
    }

    #[tokio::test]
    async fn test_grep_max_results_limits() {
        let dir = setup_fixture();
        let out = GrepTool
            .execute(json!({
                "pattern": "fn|const",
                "path": dir.to_string_lossy(),
                "include": "*.rs",
                "max_results": 1
            }))
            .await
            .unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines.len(),
            2,
            "expected 1 match + 1 truncation line: {out}"
        );
        assert!(lines[1].contains("truncated at 1 matches"), "out={out}");
    }

    #[tokio::test]
    async fn test_grep_keeps_github_and_skips_build_dirs() {
        let dir = setup_fixture();
        let gh = dir.join(".github").join("workflows");
        std::fs::create_dir_all(&gh).unwrap();
        std::fs::write(gh.join("ci.yml"), "name: ci-needle\n").unwrap();

        for skipped in [
            ".git",
            "node_modules",
            "target",
            ".venv",
            "venv",
            "dist",
            "build",
            "__pycache__",
            ".next",
        ] {
            let d = dir.join(skipped);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("hit.txt"), "ci-needle\n").unwrap();
        }

        let out = GrepTool
            .execute(json!({
                "pattern": "ci-needle",
                "path": dir.to_string_lossy()
            }))
            .await
            .unwrap();
        assert!(out.contains("ci.yml"), "must not skip .github: {out}");
        for skipped in [
            ".git",
            "node_modules",
            "target",
            ".venv",
            "venv",
            "dist",
            "build",
            "__pycache__",
            ".next",
        ] {
            assert!(
                !out.contains(&format!("{skipped}/hit.txt")),
                "{skipped} should be skipped: {out}"
            );
        }
    }

    #[tokio::test]
    async fn test_grep_honors_gitignore() {
        let dir = setup_fixture();
        std::fs::write(dir.join(".gitignore"), "*.log\nignored_dir/\n!keep.log\n").unwrap();
        std::fs::write(dir.join("app.log"), "secret_needle\n").unwrap();
        std::fs::write(dir.join("keep.log"), "secret_needle\n").unwrap();
        let ig_dir = dir.join("ignored_dir");
        std::fs::create_dir_all(&ig_dir).unwrap();
        std::fs::write(ig_dir.join("file.txt"), "secret_needle\n").unwrap();

        let out = GrepTool
            .execute(json!({
                "pattern": "secret_needle",
                "path": dir.to_string_lossy()
            }))
            .await
            .unwrap();
        assert!(
            out.contains("keep.log"),
            "negated pattern should match: {out}"
        );
        assert!(!out.contains("app.log"), "*.log should be ignored: {out}");
        assert!(
            !out.contains("ignored_dir"),
            "ignored_dir should be ignored: {out}"
        );
    }

    #[tokio::test]
    async fn test_grep_skips_binary_and_over_2mb_files() {
        let dir = setup_fixture();
        std::fs::write(dir.join("binary.dat"), b"header\x00binary_needle\n").unwrap();
        let mut big = "a".repeat(2 * 1_048_576 + 100);
        big.push_str("\nbig_needle\n");
        std::fs::write(dir.join("big.txt"), big).unwrap();

        let out1 = GrepTool
            .execute(json!({
                "pattern": "binary_needle|big_needle",
                "path": dir.to_string_lossy()
            }))
            .await
            .unwrap();
        assert_eq!(out1, "No matches found.");
    }

    #[tokio::test]
    async fn test_grep_caps_line_length_and_supports_case_insensitive() {
        let dir = setup_fixture();
        let long_line = format!("NeedleStart_{}_NeedleEnd\n", "x".repeat(800));
        std::fs::write(dir.join("long.txt"), long_line).unwrap();

        let out = GrepTool
            .execute(json!({
                "pattern": "needlestart",
                "path": dir.to_string_lossy(),
                "case_insensitive": true
            }))
            .await
            .unwrap();
        assert!(out.contains("long.txt:1: NeedleStart_"), "out={out}");
        assert!(
            !out.contains("NeedleEnd"),
            "line should be capped at 500 chars: {out}"
        );
        assert!(
            out.contains("..."),
            "truncated line should have ellipsis: {out}"
        );
    }

    #[tokio::test]
    async fn test_grep_parallel_tree_honors_slash_gitignore_and_returns_deterministic_hits() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join(".gitignore"), "generated/*.rs\n*.bak\n").unwrap();

        let gen_dir = root.join("generated");
        std::fs::create_dir_all(&gen_dir).unwrap();
        std::fs::write(gen_dir.join("auto.rs"), "needle_hit_ignored\n").unwrap();

        for i in 0..8 {
            let sub = root.join(format!("pkg_{i}"));
            std::fs::create_dir_all(&sub).unwrap();
            for j in 0..25 {
                let body = if j == 12 {
                    format!("line 1\nlet target_{i} = \"needle_hit\";\nline 3\n")
                } else {
                    "fn filler() { let x = 42; }\n".repeat(40)
                };
                std::fs::write(sub.join(format!("mod_{j:02}.rs")), body).unwrap();
            }
            std::fs::write(sub.join("skip.bak"), "needle_hit\n").unwrap();
        }

        let out = GrepTool
            .execute(json!({
                "pattern": "needle_hit",
                "path": root.to_string_lossy(),
                "include": "*.rs",
                "max_results": 50
            }))
            .await
            .unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines.len(),
            8,
            "expected 8 matching files across 8 packages: {out}"
        );
        assert!(
            !out.contains("generated/auto.rs"),
            "slash gitignore must skip generated/*.rs: {out}"
        );
        assert!(!out.contains("skip.bak"));
        // Deterministic sorted order
        let mut sorted = lines.clone();
        sorted.sort();
        assert_eq!(lines, sorted);
    }
}
