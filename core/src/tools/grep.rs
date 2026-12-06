use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use super::Tool;

const MAX_GREP_FILE_BYTES: u64 = 2 * 1_048_576;
const BINARY_PROBE_BYTES: usize = 8192;
const MAX_DISPLAY_LINE_CHARS: usize = 500;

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

/// Shared workspace traversal filter for `grep` and `glob`: skips noisy build
/// / dependency / hidden directories (while keeping `.github`) and honors
/// root `.gitignore` patterns using `glob::Pattern`.
pub(crate) struct WorkspaceFilter {
    gitignore_root: PathBuf,
    rules: Vec<IgnoreRule>,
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
        let abs_start = std::fs::canonicalize(start_dir).unwrap_or_else(|_| start_dir.to_path_buf());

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

        Self {
            gitignore_root,
            rules,
        }
    }

    pub(crate) fn should_skip_name(name: &str) -> bool {
        if SKIP_DIRS.contains(&name) {
            return true;
        }
        name.starts_with('.') && name != ".github"
    }

    pub(crate) fn is_ignored(&self, path: &Path, is_dir: bool) -> bool {
        if self.rules.is_empty() {
            return false;
        }
        let abs_path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let rel = match abs_path.strip_prefix(&self.gitignore_root) {
            Ok(r) => r,
            Err(_) => match path.strip_prefix(&self.gitignore_root) {
                Ok(r) => r,
                Err(_) => return false,
            },
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if rel_str.is_empty() {
            return false;
        }
        let file_name = rel
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");

        let opts = glob::MatchOptions {
            case_sensitive: true,
            require_literal_separator: true,
            require_literal_leading_dot: false,
        };

        let mut ignored = false;
        for rule in &self.rules {
            if rule.dir_only && !is_dir {
                continue;
            }
            let matched = if !rule.has_slash {
                rule.pattern.matches_with(file_name, opts)
            } else {
                rule.pattern.matches_with(&rel_str, opts)
                    || rule
                        .stripped_star_star
                        .as_ref()
                        .is_some_and(|p| p.matches_with(&rel_str, opts))
            };
            if matched {
                ignored = !rule.negated;
            }
        }
        ignored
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

    async fn execute(&self, args: Value) -> Result<String> {
        let pattern = args["pattern"].as_str().context("missing 'pattern'")?;
        let path = args["path"].as_str().unwrap_or(".");
        let working_dir = args.get("_working_dir").and_then(|v| v.as_str());
        let include = args["include"].as_str();
        let case_insensitive = args
            .get("case_insensitive")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let max_results = args["max_results"].as_u64().unwrap_or(50) as usize;

        let regex = regex::RegexBuilder::new(pattern)
            .case_insensitive(case_insensitive)
            .build()
            .with_context(|| format!("invalid regex pattern: {pattern}"))?;

        let include_pattern = match include {
            Some(ext_filter) => Some(
                glob::Pattern::new(ext_filter)
                    .with_context(|| format!("invalid include pattern: {ext_filter}"))?,
            ),
            None => None,
        };

        let mut results: Vec<String> = Vec::new();
        let mut truncated = false;
        let search_root = crate::paths::resolve_tool_path(path, None, None, working_dir);
        let filter = WorkspaceFilter::for_root(&search_root);

        search_path(
            &search_root,
            &regex,
            include_pattern.as_ref(),
            &filter,
            &mut results,
            max_results,
            &mut truncated,
        )
        .await?;

        if results.is_empty() {
            return Ok("No matches found.".to_string());
        }

        let mut out = results.join("\n");
        if truncated {
            out.push_str(&format!(
                "\n[... truncated at {max_results} matches; narrow your pattern or path]"
            ));
        }
        Ok(out)
    }
}

async fn search_path(
    path: &Path,
    regex: &regex::Regex,
    include: Option<&glob::Pattern>,
    filter: &WorkspaceFilter,
    results: &mut Vec<String>,
    max: usize,
    truncated: &mut bool,
) -> Result<()> {
    if *truncated {
        return Ok(());
    }

    if path.is_file() {
        if let Some(pattern) = include {
            if let Some(file_name) = path.file_name().and_then(|n| n.to_str())
                && !pattern.matches(file_name)
            {
                return Ok(());
            }
        }

        if let Ok(meta) = tokio::fs::metadata(path).await
            && meta.len() > MAX_GREP_FILE_BYTES
        {
            return Ok(());
        }

        let Ok(bytes) = tokio::fs::read(path).await else {
            return Ok(());
        };
        if bytes[..bytes.len().min(BINARY_PROBE_BYTES)].contains(&0u8) {
            return Ok(());
        }
        let Ok(content) = std::str::from_utf8(&bytes) else {
            return Ok(());
        };

        for (line_num, line) in content.lines().enumerate() {
            if regex.is_match(line) {
                if results.len() >= max {
                    *truncated = true;
                    break;
                }
                let trimmed = line.trim();
                let display_line = if trimmed.chars().count() > MAX_DISPLAY_LINE_CHARS {
                    let prefix: String = trimmed.chars().take(MAX_DISPLAY_LINE_CHARS).collect();
                    format!("{prefix}...")
                } else {
                    trimmed.to_string()
                };
                results.push(format!("{}:{}: {}", path.display(), line_num + 1, display_line));
            }
        }
    } else if path.is_dir() {
        let mut entries = tokio::fs::read_dir(path)
            .await
            .with_context(|| format!("failed to read dir: {}", path.display()))?;

        while let Some(entry) = entries.next_entry().await? {
            if *truncated {
                break;
            }
            let file_type = entry.file_type().await?;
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
            if filter.is_ignored(&entry_path, is_dir) {
                continue;
            }

            if is_dir || file_type.is_file() {
                Box::pin(search_path(
                    &entry_path,
                    regex,
                    include,
                    filter,
                    results,
                    max,
                    truncated,
                ))
                .await?;
            }
        }
    }

    Ok(())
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
        assert_eq!(lines.len(), 2, "expected 1 match + 1 truncation line: {out}");
        assert!(lines[1].contains("truncated at 1 matches"), "out={out}");
    }

    #[tokio::test]
    async fn test_grep_keeps_github_and_skips_build_dirs() {
        let dir = setup_fixture();
        let gh = dir.join(".github").join("workflows");
        std::fs::create_dir_all(&gh).unwrap();
        std::fs::write(gh.join("ci.yml"), "name: ci-needle\n").unwrap();

        for skipped in [".git", "node_modules", "target", ".venv", "venv", "dist", "build", "__pycache__", ".next"] {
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
        for skipped in [".git", "node_modules", "target", ".venv", "venv", "dist", "build", "__pycache__", ".next"] {
            assert!(!out.contains(&format!("{skipped}/hit.txt")), "{skipped} should be skipped: {out}");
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
        assert!(out.contains("keep.log"), "negated pattern should match: {out}");
        assert!(!out.contains("app.log"), "*.log should be ignored: {out}");
        assert!(!out.contains("ignored_dir"), "ignored_dir should be ignored: {out}");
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
        assert!(!out.contains("NeedleEnd"), "line should be capped at 500 chars: {out}");
        assert!(out.contains("..."), "truncated line should have ellipsis: {out}");
    }
}
