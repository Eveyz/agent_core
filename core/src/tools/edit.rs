use crate::tools::Tool;
use anyhow::Result;
use serde_json::Value;
use similar::{ChangeTag, TextDiff};
use std::fmt::Write as _;
use std::io::Read;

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

    fn has_static_schema(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let file_path = args["file_path"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing 'file_path'"))?
            .to_string();
        let old_string = args["old_string"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing 'old_string'"))?
            .to_string();
        let new_string = args["new_string"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing 'new_string'"))?
            .to_string();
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
        let resolved_path = crate::paths::resolve_tool_path_for_read(
            &file_path,
            session_id,
            prompt_id,
            working_dir,
        );
        let resolved_path_str = resolved_path.to_string_lossy().to_string();

        // Consolidate read + metadata + apply_edit + atomic write/chmod/rename +
        // diff generation into a single blocking task (1 pool hop instead of 5,
        // and no CPU-heavy TextDiff on Tokio async worker threads).
        tokio::task::spawn_blocking(move || -> Result<String> {
            let mut file = std::fs::File::open(&resolved_path)
                .map_err(|e| anyhow::anyhow!("failed to read '{}': {}", resolved_path_str, e))?;
            let meta = file.metadata().ok();
            let orig_perms = meta.as_ref().map(|m| m.permissions());
            let mut old_content =
                String::with_capacity(meta.map(|m| m.len() as usize).unwrap_or(0));
            file.read_to_string(&mut old_content)
                .map_err(|e| anyhow::anyhow!("failed to read '{}': {}", resolved_path_str, e))?;
            drop(file);

            let (new_content, first_start, first_end) = apply_edit(
                &old_content,
                &old_string,
                &new_string,
                replace_all,
                &resolved_path_str,
            )?;

            // Atomic write: unique temp file (avoids extension collision across
            // files sharing a stem like mod.rs/mod.py), preserve permissions, then rename.
            let tmp_path = std::path::PathBuf::from(format!(
                "{}.{}.tmp.edit",
                resolved_path_str,
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::write(&tmp_path, &new_content)?;
            if let Some(perms) = orig_perms
                && let Err(e) = std::fs::set_permissions(&tmp_path, perms)
            {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(e.into());
            }
            if let Err(e) = std::fs::rename(&tmp_path, &resolved_path) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(e.into());
            }

            // Compute the line range of the edited region (1-based) in the
            // *original* file, so the UI can show "Edited lines L12–L18".
            let line_start = count_newlines(&old_content.as_bytes()[..first_start]) + 1;
            let line_end =
                line_start + count_newlines(&old_content.as_bytes()[first_start..first_end]);

            // Generate unified diff (scoped to a local ±4-line window for single-hunk
            // edits on large files so editing 2 lines in a 20k-line file stays O(1)).
            let (diff_str, additions, deletions) = build_unified_diff(
                &file_path,
                &old_content,
                &new_content,
                first_start,
                first_end,
                replace_all,
            );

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
        })
        .await?
    }
}

#[inline]
fn count_newlines(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| b == b'\n').count()
}

/// Build unified diff + exact (additions, deletions) counts in a single pass.
/// For single-hunk edits (`!replace_all`) on files > 8 KB, scopes `TextDiff` to
/// a local ±4-line window around `[first_start..first_end]` and adjusts hunk
/// headers by the window's starting line offset.
fn build_unified_diff(
    file_path: &str,
    old_content: &str,
    new_content: &str,
    first_start: usize,
    first_end: usize,
    replace_all: bool,
) -> (String, usize, usize) {
    let (old_slice, new_slice, line_offset) = if !replace_all && old_content.len() > 8192 {
        let tail_len = old_content.len().saturating_sub(first_end);
        let new_end = new_content.len().saturating_sub(tail_len);
        let ctx_start = rewind_lines(old_content.as_bytes(), first_start, 4);
        let old_ctx_end = advance_lines(old_content.as_bytes(), first_end, 4);
        let new_ctx_end = advance_lines(new_content.as_bytes(), new_end, 4);
        let offset = count_newlines(&old_content.as_bytes()[..ctx_start]);
        (
            &old_content[ctx_start..old_ctx_end],
            &new_content[ctx_start..new_ctx_end],
            offset,
        )
    } else {
        (old_content, new_content, 0)
    };

    let diff = TextDiff::from_lines(old_slice, new_slice);
    let groups = diff.grouped_ops(3);
    if groups.is_empty() {
        return (String::new(), 0, 0);
    }

    let mut out = String::with_capacity(512);
    let _ = writeln!(out, "--- {file_path}");
    let _ = writeln!(out, "+++ {file_path}");

    let mut additions = 0usize;
    let mut deletions = 0usize;

    for group in groups {
        let (Some(first_op), Some(last_op)) = (group.first(), group.last()) else {
            continue;
        };
        let old_start = first_op.old_range().start + line_offset;
        let old_end = last_op.old_range().end + line_offset;
        let new_start = first_op.new_range().start + line_offset;
        let new_end = last_op.new_range().end + line_offset;
        let old_len = old_end - old_start;
        let new_len = new_end - new_start;

        let old_hdr_start = if old_len == 0 {
            old_start
        } else {
            old_start + 1
        };
        let new_hdr_start = if new_len == 0 {
            new_start
        } else {
            new_start + 1
        };
        let _ = writeln!(
            out,
            "@@ -{},{} +{},{} @@",
            old_hdr_start, old_len, new_hdr_start, new_len
        );

        for op in group {
            for change in diff.iter_changes(&op) {
                let sign = match change.tag() {
                    ChangeTag::Delete => {
                        deletions += 1;
                        '-'
                    }
                    ChangeTag::Insert => {
                        additions += 1;
                        '+'
                    }
                    ChangeTag::Equal => ' ',
                };
                out.push(sign);
                let val = change.value();
                out.push_str(val);
                if !val.ends_with('\n') {
                    out.push('\n');
                    out.push_str("\\ No newline at end of file\n");
                }
            }
        }
    }

    (out, additions, deletions)
}

/// Find the byte offset of the line start `lines_before` full lines before `pos`.
fn rewind_lines(bytes: &[u8], pos: usize, lines_before: usize) -> usize {
    let mut cur = pos.min(bytes.len());
    // Move to the start of the line containing `pos`.
    while cur > 0 && bytes[cur - 1] != b'\n' {
        cur -= 1;
    }
    let mut remaining = lines_before;
    while cur > 0 && remaining > 0 {
        cur -= 1; // step over '\n'
        while cur > 0 && bytes[cur - 1] != b'\n' {
            cur -= 1;
        }
        remaining -= 1;
    }
    cur
}

/// Find the byte offset of the line end `lines_after` full lines after `pos`.
fn advance_lines(bytes: &[u8], pos: usize, lines_after: usize) -> usize {
    let mut cur = pos.min(bytes.len());
    // Finish the current line (include its trailing '\n' if present).
    if let Some(rel) = bytes[cur..].iter().position(|&b| b == b'\n') {
        cur += rel + 1;
    } else {
        return bytes.len();
    }
    let mut remaining = lines_after;
    while cur < bytes.len() && remaining > 0 {
        if let Some(rel) = bytes[cur..].iter().position(|&b| b == b'\n') {
            cur += rel + 1;
            remaining -= 1;
        } else {
            return bytes.len();
        }
    }
    cur
}

/// Single-pass locate + uniqueness check + direct slice splice (replaces 3 full scans).
fn try_replace_exact(
    haystack: &str,
    needle: &str,
    replacement: &str,
    replace_all: bool,
    resolved_path_str: &str,
) -> Result<Option<(String, usize, usize)>> {
    let Some(start) = haystack.find(needle) else {
        return Ok(None);
    };
    let end = start + needle.len();

    if !replace_all {
        if haystack[end..].contains(needle) {
            let total = 1 + haystack[end..].matches(needle).count();
            anyhow::bail!(
                "old_string found {} times in '{}'; provide more context to make it unique or set replace_all=true",
                total,
                resolved_path_str
            );
        }
        let mut updated = String::with_capacity(haystack.len() - needle.len() + replacement.len());
        updated.push_str(&haystack[..start]);
        updated.push_str(replacement);
        updated.push_str(&haystack[end..]);
        return Ok(Some((updated, start, end)));
    }

    let updated = haystack.replace(needle, replacement);
    Ok(Some((updated, start, end)))
}

fn apply_edit(
    old_content: &str,
    old_string: &str,
    new_string: &str,
    replace_all: bool,
    resolved_path_str: &str,
) -> Result<(String, usize, usize)> {
    // 1. Exact byte match (single-pass find + splice).
    if let Some(res) = try_replace_exact(
        old_content,
        old_string,
        new_string,
        replace_all,
        resolved_path_str,
    )? {
        return Ok(res);
    }

    // 2. CRLF / LF line-ending normalization while preserving file's line endings.
    let file_has_crlf = old_content.contains("\r\n");
    if file_has_crlf && !old_string.contains("\r\n") && old_string.contains('\n') {
        let old_crlf = old_string.replace('\n', "\r\n");
        let new_crlf = new_string.replace("\r\n", "\n").replace('\n', "\r\n");
        if let Some(res) = try_replace_exact(
            old_content,
            &old_crlf,
            &new_crlf,
            replace_all,
            resolved_path_str,
        )? {
            return Ok(res);
        }
    } else if !file_has_crlf && old_string.contains("\r\n") {
        let old_lf = old_string.replace("\r\n", "\n");
        let new_lf = new_string.replace("\r\n", "\n");
        if let Some(res) = try_replace_exact(
            old_content,
            &old_lf,
            &new_lf,
            replace_all,
            resolved_path_str,
        )? {
            return Ok(res);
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
        assert_eq!(
            tokio::fs::read_to_string(&py).await.unwrap(),
            "def y(): pass\n"
        );
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains("tmp.edit"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
    }

    #[tokio::test]
    async fn test_edit_large_file_scoped_diff_preserves_exact_hunk_line_numbers() {
        use std::fmt::Write;
        let path = tmp_path("large_scoped.rs");
        let mut content = String::with_capacity(60_000);
        for i in 1..=2000 {
            writeln!(&mut content, "const LINE_{i:04}: usize = {i};").unwrap();
        }
        assert!(content.len() > 8192);
        tokio::fs::write(&path, &content).await.unwrap();

        let out = EditTool
            .execute(json!({
                "file_path": path.to_string_lossy(),
                "old_string": "const LINE_1500: usize = 1500;",
                "new_string": "const LINE_1500: usize = 9999;"
            }))
            .await
            .unwrap();

        assert!(
            out.contains("Edited lines 1500–1500 (1 addition, 1 deletion)"),
            "out={out}"
        );
        assert!(
            out.contains("@@ -1497,7 +1497,7 @@"),
            "scoped diff must preserve exact 1-based hunk line numbers: {out}"
        );
        assert!(out.contains("-const LINE_1500: usize = 1500;"));
        assert!(out.contains("+const LINE_1500: usize = 9999;"));
    }
}
