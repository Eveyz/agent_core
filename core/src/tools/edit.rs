use crate::tools::Tool;
use anyhow::Result;
use serde_json::Value;
use similar::TextDiff;

pub struct EditTool;

#[async_trait::async_trait]
impl Tool for EditTool {
    fn name(&self) -> &str {
        "edit"
    }

    fn description(&self) -> &str {
        "Modify an existing file by replacing an exact string. Read the file first to get the exact old_string, then provide old_string and new_string. Use this for ALL edits to existing files — never use write_file for small changes."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "file_path": {"type": "string", "description": "Absolute path to file"},
                "old_string": {"type": "string", "description": "Exact string to replace"},
                "new_string": {"type": "string", "description": "Replacement string"},
                "replace_all": {"type": "boolean", "description": "Replace all occurrences instead of requiring a unique match (default: false)"}
            },
            "required": ["file_path", "old_string", "new_string"]
        })
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let file_path = args["file_path"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing 'file_path'"))?;
        let old_string = args["old_string"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing 'old_string'"))?;
        let new_string = args["new_string"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing 'new_string'"))?;
        let replace_all = args
            .get("replace_all")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        if old_string.is_empty() {
            anyhow::bail!("old_string must not be empty");
        }

        let session_id = args.get("_session_id").and_then(|v| v.as_str());
        let prompt_id = args.get("_prompt_id").and_then(|v| v.as_str());
        let working_dir = args.get("_working_dir").and_then(|v| v.as_str());
        let resolved_path =
            crate::paths::resolve_tool_path(file_path, session_id, prompt_id, working_dir);
        let resolved_path_str = resolved_path.to_string_lossy().to_string();

        let old_content = tokio::fs::read_to_string(&resolved_path)
            .await
            .map_err(|e| anyhow::anyhow!("failed to read '{}': {}", resolved_path_str, e))?;

        let orig_perms = tokio::fs::metadata(&resolved_path)
            .await
            .ok()
            .map(|m| m.permissions());

        let (new_content, first_start, first_end) =
            apply_edit(&old_content, old_string, new_string, replace_all, &resolved_path_str)?;

        // Atomic write: unique temp file (avoids extension collision across
        // files sharing a stem like mod.rs/mod.py), preserve permissions, then rename.
        let tmp_path = std::path::PathBuf::from(format!(
            "{}.{}.tmp.edit",
            resolved_path_str,
            uuid::Uuid::new_v4().simple()
        ));
        tokio::fs::write(&tmp_path, &new_content).await?;
        if let Some(perms) = orig_perms
            && let Err(e) = tokio::fs::set_permissions(&tmp_path, perms).await
        {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(e.into());
        }
        if let Err(e) = tokio::fs::rename(&tmp_path, &resolved_path).await {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(e.into());
        }

        // Compute the line range of the edited region (1-based) in the
        // *original* file, so the UI can show "Edited lines L12–L18".
        let line_start = old_content[..first_start].matches('\n').count() + 1;
        let line_end = line_start + old_content[first_start..first_end].matches('\n').count();

        // Generate unified diff for the change
        let diff = TextDiff::from_lines(&old_content, &new_content);
        let mut diff_bytes = Vec::new();
        diff.unified_diff()
            .header(file_path, file_path)
            .context_radius(3)
            .to_writer(&mut diff_bytes)?;
        let diff_str = String::from_utf8(diff_bytes)?;

        // Count additions / deletions (exclude header lines)
        let additions = diff_str
            .lines()
            .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
            .count();
        let deletions = diff_str
            .lines()
            .filter(|l| l.starts_with('-') && !l.starts_with("---"))
            .count();

        Ok(format!(
            "Edited lines {}–{} ({} {}, {} {})\n{}",
            line_start,
            line_end,
            additions,
            if additions == 1 {
                "addition"
            } else {
                "additions"
            },
            deletions,
            if deletions == 1 {
                "deletion"
            } else {
                "deletions"
            },
            diff_str
        ))
    }
}

fn apply_edit(
    old_content: &str,
    old_string: &str,
    new_string: &str,
    replace_all: bool,
    resolved_path_str: &str,
) -> Result<(String, usize, usize)> {
    // 1. Exact byte match.
    let exact_count = old_content.matches(old_string).count();
    if exact_count > 1 && !replace_all {
        anyhow::bail!(
            "old_string found {} times in '{}'; provide more context to make it unique or set replace_all=true",
            exact_count,
            resolved_path_str
        );
    }
    if exact_count >= 1 {
        let start = old_content.find(old_string).unwrap_or(0);
        let end = start + old_string.len();
        let updated = if replace_all {
            old_content.replace(old_string, new_string)
        } else {
            old_content.replacen(old_string, new_string, 1)
        };
        return Ok((updated, start, end));
    }

    // 2. CRLF / LF line-ending normalization while preserving file's line endings.
    let file_has_crlf = old_content.contains("\r\n");
    if file_has_crlf && !old_string.contains("\r\n") && old_string.contains('\n') {
        let old_crlf = old_string.replace('\n', "\r\n");
        let new_crlf = new_string.replace("\r\n", "\n").replace('\n', "\r\n");
        let count = old_content.matches(&old_crlf).count();
        if count > 1 && !replace_all {
            anyhow::bail!(
                "old_string found {} times in '{}'; provide more context to make it unique or set replace_all=true",
                count,
                resolved_path_str
            );
        }
        if count >= 1 {
            let start = old_content.find(&old_crlf).unwrap_or(0);
            let end = start + old_crlf.len();
            let updated = if replace_all {
                old_content.replace(&old_crlf, &new_crlf)
            } else {
                old_content.replacen(&old_crlf, &new_crlf, 1)
            };
            return Ok((updated, start, end));
        }
    } else if !file_has_crlf && old_string.contains("\r\n") {
        let old_lf = old_string.replace("\r\n", "\n");
        let new_lf = new_string.replace("\r\n", "\n");
        let count = old_content.matches(&old_lf).count();
        if count > 1 && !replace_all {
            anyhow::bail!(
                "old_string found {} times in '{}'; provide more context to make it unique or set replace_all=true",
                count,
                resolved_path_str
            );
        }
        if count >= 1 {
            let start = old_content.find(&old_lf).unwrap_or(0);
            let end = start + old_lf.len();
            let updated = if replace_all {
                old_content.replace(&old_lf, &new_lf)
            } else {
                old_content.replacen(&old_lf, &new_lf, 1)
            };
            return Ok((updated, start, end));
        }
    }

    // 3. Per-line trailing-whitespace (`trim_end()`) normalized match.
    if let Some(spans) = find_trimmed_end_line_spans(old_content, old_string) {
        if spans.len() > 1 && !replace_all {
            anyhow::bail!(
                "old_string found {} times (ignoring trailing whitespace) in '{}'; provide more context to make it unique or set replace_all=true",
                spans.len(),
                resolved_path_str
            );
        }
        let replacement = if file_has_crlf {
            new_string.replace("\r\n", "\n").replace('\n', "\r\n")
        } else {
            new_string.replace("\r\n", "\n")
        };
        let mut updated = String::with_capacity(old_content.len() + replacement.len());
        let mut cursor = 0usize;
        let apply_count = if replace_all { spans.len() } else { 1 };
        for &(start, end) in &spans[..apply_count] {
            updated.push_str(&old_content[cursor..start]);
            updated.push_str(&replacement);
            cursor = end;
        }
        updated.push_str(&old_content[cursor..]);
        let (first_start, first_end) = spans[0];
        return Ok((updated, first_start, first_end));
    }

    if has_read_file_line_numbers(old_string) {
        anyhow::bail!(
            "old_string not found in '{}'. Hint: old_string appears to contain read_file line-number prefixes (e.g. '     1\\t'); strip the leading '<number>\\t' prefix and provide only the raw file text.",
            resolved_path_str
        );
    }

    anyhow::bail!("old_string not found in '{}'", resolved_path_str);
}

struct LineSpan<'a> {
    start: usize,
    end_excl_eol: usize,
    end_incl_eol: usize,
    trimmed_end: &'a str,
    has_eol: bool,
}

fn split_line_spans(content: &str) -> Vec<LineSpan<'_>> {
    let mut spans = Vec::new();
    let bytes = content.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let end_excl = if i > start && bytes[i - 1] == b'\r' {
                i - 1
            } else {
                i
            };
            spans.push(LineSpan {
                start,
                end_excl_eol: end_excl,
                end_incl_eol: i + 1,
                trimmed_end: content[start..end_excl].trim_end(),
                has_eol: true,
            });
            start = i + 1;
        }
        i += 1;
    }
    if start < bytes.len() {
        spans.push(LineSpan {
            start,
            end_excl_eol: bytes.len(),
            end_incl_eol: bytes.len(),
            trimmed_end: content[start..].trim_end(),
            has_eol: false,
        });
    }
    spans
}

fn find_trimmed_end_line_spans(old_content: &str, old_string: &str) -> Option<Vec<(usize, usize)>> {
    let old_norm = old_string.replace("\r\n", "\n");
    let has_trailing_nl = old_norm.ends_with('\n');
    let body = if has_trailing_nl {
        &old_norm[..old_norm.len() - 1]
    } else {
        old_norm.as_str()
    };
    let needle_lines: Vec<&str> = body.split('\n').map(str::trim_end).collect();
    if needle_lines.is_empty() {
        return None;
    }

    let content_lines = split_line_spans(old_content);
    if content_lines.len() < needle_lines.len() {
        return None;
    }

    let mut matches = Vec::new();
    let mut idx = 0usize;
    while idx + needle_lines.len() <= content_lines.len() {
        let window = &content_lines[idx..idx + needle_lines.len()];
        let all_match = window
            .iter()
            .zip(needle_lines.iter())
            .all(|(line, needle)| line.trimmed_end == *needle);
        let eol_ok = !has_trailing_nl || window.last().is_some_and(|l| l.has_eol);
        if all_match && eol_ok {
            let span_start = window[0].start;
            let last = window.last().unwrap();
            let span_end = if has_trailing_nl {
                last.end_incl_eol
            } else {
                last.end_excl_eol
            };
            matches.push((span_start, span_end));
            idx += needle_lines.len();
        } else {
            idx += 1;
        }
    }

    if matches.is_empty() {
        None
    } else {
        Some(matches)
    }
}

fn has_read_file_line_numbers(s: &str) -> bool {
    s.lines().any(|line| {
        let trimmed = line.trim_start_matches(' ');
        let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
        digits > 0 && trimmed.as_bytes().get(digits) == Some(&b'\t')
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn tmp_path(name: &str) -> PathBuf {
        // Per-test unique subdir so parallel calls don't clobber each other.
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("edit_tool_tests_{id}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[tokio::test]
    async fn test_edit_basic_replacement() {
        let path = tmp_path("basic.txt");
        tokio::fs::write(&path, "hello world\n").await.unwrap();
        let out = EditTool
            .execute(json!({
                "file_path": path.to_string_lossy(),
                "old_string": "world",
                "new_string": "rust"
            }))
            .await
            .unwrap();
        let after = tokio::fs::read_to_string(&path).await.unwrap();
        assert_eq!(after, "hello rust\n");
        assert!(out.contains("Edited lines"));
    }

    #[tokio::test]
    async fn test_edit_no_temp_file_left() {
        let path = tmp_path("temp_check.txt");
        tokio::fs::write(&path, "a\n").await.unwrap();
        let _ = EditTool
            .execute(json!({
                "file_path": path.to_string_lossy(),
                "old_string": "a",
                "new_string": "b"
            }))
            .await
            .unwrap();
        let tmp = path.with_extension("tmp.edit");
        assert!(!tmp.exists(), "temp edit file should not remain");
    }

    #[tokio::test]
    async fn test_edit_old_string_not_found_errors() {
        let path = tmp_path("missing.txt");
        tokio::fs::write(&path, "content\n").await.unwrap();
        let res = EditTool
            .execute(json!({
                "file_path": path.to_string_lossy(),
                "old_string": "nope",
                "new_string": "x"
            }))
            .await;
        assert!(res.is_err());
        assert!(
            res.unwrap_err()
                .to_string()
                .contains("old_string not found")
        );
    }

    #[tokio::test]
    async fn test_edit_multiple_matches_errors() {
        let path = tmp_path("multi.txt");
        tokio::fs::write(&path, "dup\ndup\ndup\n").await.unwrap();
        let res = EditTool
            .execute(json!({
                "file_path": path.to_string_lossy(),
                "old_string": "dup",
                "new_string": "x"
            }))
            .await;
        assert!(res.is_err());
        let msg = res.unwrap_err().to_string();
        assert!(
            msg.contains("found 3 times") || msg.contains("found 3"),
            "msg = {msg}"
        );
    }

    #[tokio::test]
    async fn test_edit_missing_params_errors() {
        let res = EditTool
            .execute(json!({"file_path": "/tmp", "old_string": "a"}))
            .await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn test_edit_multiline_string() {
        let path = tmp_path("multiline.txt");
        let original = "fn main() {\n    println!(\"hi\");\n}\n";
        tokio::fs::write(&path, original).await.unwrap();
        let _ = EditTool
            .execute(json!({
                "file_path": path.to_string_lossy(),
                "old_string": "    println!(\"hi\");",
                "new_string": "    println!(\"hello\");\n    println!(\"world\");"
            }))
            .await
            .unwrap();
        let after = tokio::fs::read_to_string(&path).await.unwrap();
        assert!(after.contains("hello"));
        assert!(after.contains("world"));
    }

    #[tokio::test]
    async fn test_edit_replace_all() {
        let path = tmp_path("replace_all.txt");
        tokio::fs::write(&path, "foo bar foo baz foo\n")
            .await
            .unwrap();
        let _ = EditTool
            .execute(json!({
                "file_path": path.to_string_lossy(),
                "old_string": "foo",
                "new_string": "qux",
                "replace_all": true
            }))
            .await
            .unwrap();
        let after = tokio::fs::read_to_string(&path).await.unwrap();
        assert_eq!(after, "qux bar qux baz qux\n");
    }

    #[tokio::test]
    async fn test_edit_crlf_preserved() {
        let path = tmp_path("crlf.txt");
        tokio::fs::write(&path, "first\r\nsecond\r\nthird\r\n")
            .await
            .unwrap();
        let _ = EditTool
            .execute(json!({
                "file_path": path.to_string_lossy(),
                "old_string": "first\nsecond",
                "new_string": "first\nSECOND"
            }))
            .await
            .unwrap();
        let after = tokio::fs::read_to_string(&path).await.unwrap();
        assert_eq!(after, "first\r\nSECOND\r\nthird\r\n");
    }

    #[tokio::test]
    async fn test_edit_trailing_whitespace_fallback_preserves_eol() {
        let path = tmp_path("ws.txt");
        tokio::fs::write(&path, "fn a() {   \r\n    old();  \r\n}\r\n")
            .await
            .unwrap();
        let _ = EditTool
            .execute(json!({
                "file_path": path.to_string_lossy(),
                "old_string": "fn a() {\n    old();\n}",
                "new_string": "fn a() {\n    new_call();\n}"
            }))
            .await
            .unwrap();
        let after = tokio::fs::read_to_string(&path).await.unwrap();
        assert_eq!(after, "fn a() {\r\n    new_call();\r\n}\r\n");
    }

    #[tokio::test]
    async fn test_edit_line_number_prefix_hint() {
        let path = tmp_path("hint.txt");
        tokio::fs::write(&path, "alpha\nbeta\n").await.unwrap();
        let err = EditTool
            .execute(json!({
                "file_path": path.to_string_lossy(),
                "old_string": "     1\talpha\n     2\tbeta",
                "new_string": "gamma"
            }))
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("read_file line-number prefixes"), "msg={msg}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_edit_preserves_0755_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let path = tmp_path("run.sh");
        tokio::fs::write(&path, "#!/bin/sh\necho old\n")
            .await
            .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let _ = EditTool
            .execute(json!({
                "file_path": path.to_string_lossy(),
                "old_string": "echo old",
                "new_string": "echo new"
            }))
            .await
            .unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "expected 0755 mode, got {mode:o}");
    }

    #[tokio::test]
    async fn test_edit_concurrent_same_stem_no_temp_collision() {
        let dir = tmp_path("stem_dir");
        std::fs::create_dir_all(&dir).unwrap();
        let rs = dir.join("mod.rs");
        let py = dir.join("mod.py");
        tokio::fs::write(&rs, "fn x() {}\n").await.unwrap();
        tokio::fs::write(&py, "def x(): pass\n").await.unwrap();

        let (r1, r2) = tokio::join!(
            EditTool.execute(json!({
                "file_path": rs.to_string_lossy(),
                "old_string": "fn x",
                "new_string": "fn y"
            })),
            EditTool.execute(json!({
                "file_path": py.to_string_lossy(),
                "old_string": "def x",
                "new_string": "def y"
            }))
        );
        r1.unwrap();
        r2.unwrap();
        assert_eq!(tokio::fs::read_to_string(&rs).await.unwrap(), "fn y() {}\n");
        assert_eq!(tokio::fs::read_to_string(&py).await.unwrap(), "def y(): pass\n");
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains("tmp.edit"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
    }
}
