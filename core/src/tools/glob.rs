use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::Tool;
use super::grep::WorkspaceFilter;

pub struct GlobTool;

#[async_trait]
impl Tool for GlobTool {
    fn name(&self) -> &str {
        "glob"
    }

    fn description(&self) -> &str {
        "Search file names and paths in the workspace matching a glob pattern (e.g. '**/*.rs', '**/SKILL.md')."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "The glob pattern to search for (e.g. '**/SKILL.md' or '**/*.rs')"
                },
                "path": {
                    "type": "string",
                    "description": "The base directory to start the glob search from (default: current directory)"
                },
                "max_results": {
                    "type": "integer",
                    "description": "Maximum number of results to return (default: 100)"
                }
            },
            "required": ["pattern"]
        })
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let pattern = args["pattern"]
            .as_str()
            .context("missing 'pattern'")?
            .to_string();
        let base_path = args["path"].as_str().unwrap_or(".").to_string();
        let working_dir = args
            .get("_working_dir")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let max_results = args["max_results"].as_u64().unwrap_or(100) as usize;

        // Directory walk + stat is blocking — run on a blocking thread.
        let lines = tokio::task::spawn_blocking(move || -> Result<Vec<String>> {
            glob::Pattern::new(&pattern)
                .with_context(|| format!("invalid glob pattern: {pattern}"))?;

            let base_dir =
                crate::paths::resolve_tool_path(&base_path, None, None, working_dir.as_deref());
            let (walk_root, rel_pattern) = if Path::new(&pattern).is_absolute() {
                split_absolute_glob(&pattern)
            } else {
                (base_dir.clone(), pattern.clone())
            };
            let display_base = base_dir;

            let matcher = glob_to_regex(&rel_pattern)
                .with_context(|| format!("invalid glob pattern: {pattern}"))?;

            if !walk_root.exists() {
                return Ok(Vec::new());
            }

            let filter = WorkspaceFilter::for_root(&walk_root);
            let mut entries: Vec<(String, Option<SystemTime>)> = Vec::new();
            walk_matching(
                &walk_root,
                &walk_root,
                &display_base,
                &matcher,
                &filter,
                &mut entries,
            )?;

            // Sort newest mtime first, breaking ties deterministically by path.
            entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

            let total = entries.len();
            let truncated = total > max_results;
            if truncated {
                entries.truncate(max_results);
            }

            let mut out: Vec<String> = entries.into_iter().map(|(p, _)| p).collect();
            if truncated {
                out.push(format!(
                    "[... truncated at {max_results} of {total} matches; narrow your pattern or path]"
                ));
            }
            Ok(out)
        })
        .await??;

        if lines.is_empty() {
            return Ok("No matching files found.".to_string());
        }

        Ok(lines.join("\n"))
    }
}

fn split_absolute_glob(pattern: &str) -> (PathBuf, String) {
    let norm = pattern.replace('\\', "/");
    let first_meta = norm.find(['*', '?', '[']).unwrap_or(norm.len());
    let prefix = &norm[..first_meta];
    let split_at = prefix.rfind('/').map(|i| i + 1).unwrap_or(0);
    let root_str = if split_at == 0 { "/" } else { &norm[..split_at] };
    let root = PathBuf::from(root_str);
    let rel = norm[split_at..].to_string();
    (root, rel)
}

fn glob_to_regex(pat: &str) -> Result<regex::Regex> {
    let norm = pat.replace('\\', "/");
    let norm = norm.strip_prefix("./").unwrap_or(&norm);
    let chars: Vec<char> = norm.chars().collect();
    let mut re = String::from("^");
    let mut i = 0usize;
    while i < chars.len() {
        match chars[i] {
            '*' => {
                if i + 1 < chars.len() && chars[i + 1] == '*' {
                    if i + 2 < chars.len() && chars[i + 2] == '/' {
                        re.push_str("(?:.*/)?");
                        i += 3;
                    } else if i > 0 && chars[i - 1] == '/' && i + 2 == chars.len() {
                        // Trailing `/**` after `/`
                        re.push_str(".*");
                        i += 2;
                    } else {
                        re.push_str(".*");
                        i += 2;
                    }
                } else {
                    re.push_str("[^/]*");
                    i += 1;
                }
            }
            '?' => {
                re.push_str("[^/]");
                i += 1;
            }
            '[' => {
                let mut j = i + 1;
                let mut cls = String::from("[");
                if j < chars.len() && chars[j] == '!' {
                    cls.push('^');
                    j += 1;
                }
                while j < chars.len() && chars[j] != ']' {
                    if chars[j] == '\\' {
                        cls.push_str("\\\\");
                    } else {
                        cls.push(chars[j]);
                    }
                    j += 1;
                }
                if j < chars.len() && chars[j] == ']' {
                    cls.push(']');
                    re.push_str(&cls);
                    i = j + 1;
                } else {
                    re.push_str("\\[");
                    i += 1;
                }
            }
            c @ ('.' | '+' | '(' | ')' | '{' | '}' | '^' | '$' | '|' | '\\') => {
                re.push('\\');
                re.push(c);
                i += 1;
            }
            c => {
                re.push(c);
                i += 1;
            }
        }
    }
    re.push('$');
    Ok(regex::Regex::new(&re)?)
}

fn walk_matching(
    dir: &Path,
    walk_root: &Path,
    display_base: &Path,
    matcher: &regex::Regex,
    filter: &WorkspaceFilter,
    out: &mut Vec<(String, Option<SystemTime>)>,
) -> Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return Ok(()),
    };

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
        let path = entry.path();
        let is_dir = file_type.is_dir();
        if filter.is_ignored(&path, is_dir) {
            continue;
        }

        if is_dir {
            walk_matching(&path, walk_root, display_base, matcher, filter, out)?;
        } else if file_type.is_file() {
            let rel = path
                .strip_prefix(walk_root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if matcher.is_match(&rel) {
                let display_path = if let Ok(r) = path.strip_prefix(display_base) {
                    r.display().to_string()
                } else {
                    path.display().to_string()
                };
                let mtime = entry.metadata().ok().and_then(|m| m.modified().ok());
                out.push((display_path, mtime));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_files() -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join("glob_tool_tests");
        std::fs::create_dir_all(&dir).unwrap();

        let sub = dir.join("nested");
        std::fs::create_dir_all(&sub).unwrap();

        let file1 = dir.join("test_file_a.txt");
        let file2 = dir.join("test_file_b.log");
        let file3 = sub.join("nested_file.txt");

        std::fs::write(&file1, "content").unwrap();
        std::fs::write(&file2, "content").unwrap();
        std::fs::write(&file3, "content").unwrap();

        (dir, file1, file3)
    }

    #[tokio::test]
    async fn test_glob_finds_matching_files() {
        let (dir, _, _) = create_test_files();
        let out = GlobTool
            .execute(json!({
                "pattern": "**/*.txt",
                "path": dir.to_string_lossy()
            }))
            .await
            .unwrap();

        assert!(out.contains("test_file_a.txt"));
        assert!(out.contains("nested/nested_file.txt"));
        assert!(!out.contains("test_file_b.log"));
    }

    #[tokio::test]
    async fn test_glob_returns_no_matching_files() {
        let (dir, _, _) = create_test_files();
        let out = GlobTool
            .execute(json!({
                "pattern": "**/*.nonexistent",
                "path": dir.to_string_lossy()
            }))
            .await
            .unwrap();

        assert_eq!(out, "No matching files found.");
    }

    #[tokio::test]
    async fn test_glob_skips_ignored_dirs_honors_gitignore_and_keeps_github() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join(".gitignore"), "*.tmp\n").unwrap();
        std::fs::write(root.join("keep.rs"), "").unwrap();
        std::fs::write(root.join("skip.tmp"), "").unwrap();

        let gh = root.join(".github").join("workflows");
        std::fs::create_dir_all(&gh).unwrap();
        std::fs::write(gh.join("test.yml"), "").unwrap();

        for d in ["node_modules", "target", ".git", ".venv", "__pycache__", ".next"] {
            let sub = root.join(d);
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(sub.join("junk.rs"), "").unwrap();
        }

        let out = GlobTool
            .execute(json!({
                "pattern": "**/*",
                "path": root.to_string_lossy()
            }))
            .await
            .unwrap();
        assert!(out.contains("keep.rs"), "out={out}");
        assert!(out.contains("test.yml"), "must keep .github: {out}");
        assert!(!out.contains("skip.tmp"), "must honor .gitignore: {out}");
        assert!(!out.contains("junk.rs"), "must skip build/vcs dirs: {out}");
    }

    #[tokio::test]
    async fn test_glob_sorts_by_mtime_desc_and_truncates_with_notice() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let old = root.join("old.txt");
        let mid = root.join("mid.txt");
        let new = root.join("new.txt");

        std::fs::write(&old, "1").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(&mid, "2").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(&new, "3").unwrap();

        let out = GlobTool
            .execute(json!({
                "pattern": "*.txt",
                "path": root.to_string_lossy(),
                "max_results": 2
            }))
            .await
            .unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 3, "expected 2 matches + truncation notice: {out}");
        // On filesystems with sub-second mtime granularity, newest comes first;
        // verify at least new.txt is first or in top 2 and truncation notice exists.
        assert!(lines[0] == "new.txt" || lines[1] == "new.txt", "lines={lines:?}");
        assert!(lines[2].contains("truncated at 2 of 3 matches"), "out={out}");
    }
}
