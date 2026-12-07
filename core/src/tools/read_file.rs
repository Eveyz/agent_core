use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader};

use super::Tool;

/// Maximum file size we will stream from (50 MB). Files larger than 1 MB are
/// streamed line-by-line with `offset`/`limit` rather than loaded whole.
const MAX_FILE_SIZE_BYTES: u64 = 50 * 1_048_576;

/// Default number of lines returned when `limit` is omitted.
const MAX_LINES_DEFAULT: usize = 300;

/// Hard cap on the returned string length (~128 KB, aligned with
/// `hygiene::policy::ACTIVE_READ_MAX_CHARS`).
const MAX_OUTPUT_CHARS: usize = 128_000;

/// 64 KB buffered reader reduces read syscalls and avoids Tokio per-8KB blocking hops.
const READ_BUF_CAPACITY: usize = 64 * 1024;

use crate::util::floor_char_boundary;

pub struct ReadFileTool;

#[async_trait]
impl Tool for ReadFileTool {
    fn name(&self) -> &str {
        "read_file"
    }

    fn description(&self) -> &str {
        "Read a text file and return its contents with line numbers. Returns up to \
300 lines by default; use `offset` and `limit` to page through larger files. \
The output is prefixed with a `[Lines X-Y in 'path']` range header and a \
continuation hint when more lines remain. Each line is shown as \
`<number>\\t<content>` — strip the leading `N\\t` prefix before using a line as \
the `old_string` for the `edit` tool (edit matches the file's raw text, not the \
line-numbered view). Streams files up to 50 MB via offset/limit (output capped at 128 KB) \
and detects binary files."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Absolute path of the file to read"
                },
                "offset": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Line number to start reading from (1-based). Default 1."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Maximum number of lines to return. Default 300."
                }
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let path = args["path"]
            .as_str()
            .context("missing required parameter 'path'")?
            .to_string();

        let offset = args["offset"].as_u64().unwrap_or(1) as usize;
        let limit = args["limit"].as_u64().unwrap_or(MAX_LINES_DEFAULT as u64) as usize;

        if offset == 0 {
            bail!("'offset' must be >= 1 (1-based line numbers)");
        }
        if limit == 0 {
            bail!("'limit' must be >= 1");
        }

        let session_id = args.get("_session_id").and_then(|v| v.as_str());
        let prompt_id = args.get("_prompt_id").and_then(|v| v.as_str());
        let working_dir = args.get("_working_dir").and_then(|v| v.as_str());
        let resolved_path =
            crate::paths::resolve_tool_path(&path, session_id, prompt_id, working_dir);
        let resolved_path_str = resolved_path.to_string_lossy().to_string();

        // Consolidate stat + open + buffered streaming + formatting into a single
        // blocking task (1 pool hop instead of 1 hop per 8 KB chunk).
        tokio::task::spawn_blocking(move || -> Result<String> {
            let file = std::fs::File::open(&resolved_path)
                .with_context(|| format!("failed to open file: {resolved_path_str}"))?;
            let total_bytes = file
                .metadata()
                .with_context(|| format!("failed to stat file: {resolved_path_str}"))?
                .len();
            if total_bytes > MAX_FILE_SIZE_BYTES {
                bail!(
                    "File is too large ({} bytes > {} byte limit). Use shell tools (e.g. head/tail/sed) to inspect slices.",
                    total_bytes,
                    MAX_FILE_SIZE_BYTES
                );
            }

            let mut reader = BufReader::with_capacity(READ_BUF_CAPACITY, file);
            let mut line_num: usize = 0;
            let mut non_empty = false;

            // Fast byte-level line skip before `offset`: scans raw `\n` directly in
            // the 64 KB buffer without per-line UTF-8 decoding or Vec allocation.
            while line_num + 1 < offset {
                let buf = reader
                    .fill_buf()
                    .with_context(|| format!("failed to read file: {resolved_path_str}"))?;
                if buf.is_empty() {
                    break;
                }
                non_empty = true;
                if buf.contains(&0u8) {
                    bail!(
                        "File appears to be binary (contains NUL bytes). read_file only handles text files."
                    );
                }
                let mut consumed = 0usize;
                while consumed < buf.len() && line_num + 1 < offset {
                    if let Some(rel) = buf[consumed..].iter().position(|&b| b == b'\n') {
                        consumed += rel + 1;
                        line_num += 1;
                    } else {
                        consumed = buf.len();
                    }
                }
                reader.consume(consumed);
            }

            let est_cap = (total_bytes as usize)
                .min(MAX_OUTPUT_CHARS)
                .min(limit.saturating_mul(96).saturating_add(256));
            let mut body = String::with_capacity(est_cap);
            let mut collected: usize = 0;
            let mut last_emitted: usize = 0;
            let mut hit_char_cap = false;
            let mut more_after = false;
            let mut raw_line = Vec::with_capacity(256);

            loop {
                raw_line.clear();
                let bytes_read = reader
                    .read_until(b'\n', &mut raw_line)
                    .with_context(|| format!("failed to read file: {resolved_path_str}"))?;
                if bytes_read == 0 {
                    break;
                }
                non_empty = true;

                // Binary probe: reject on NUL bytes.
                if raw_line.contains(&0u8) {
                    bail!(
                        "File appears to be binary (contains NUL bytes). read_file only handles text files."
                    );
                }

                let line_str = std::str::from_utf8(&raw_line)
                    .with_context(|| format!("failed to read file as UTF-8: {resolved_path_str}"))?;

                line_num += 1;

                // Strip the trailing newline so numbering is stable; we re-add it.
                let trimmed = line_str.strip_suffix('\n').unwrap_or(line_str);
                let trimmed = trimmed.strip_suffix('\r').unwrap_or(trimmed);

                let prefix_len = line_number_prefix_len(line_num);
                let line_out_len = prefix_len + trimmed.len() + 1;

                if body.len() + line_out_len > MAX_OUTPUT_CHARS {
                    if body.is_empty() {
                        let budget = MAX_OUTPUT_CHARS.saturating_sub(prefix_len + 1);
                        let end_byte = floor_char_boundary(trimmed, budget);
                        let _ = writeln!(body, "{:>6}\t{}", line_num, &trimmed[..end_byte]);
                        last_emitted = line_num;
                        collected += 1;
                        more_after = !reader.fill_buf().unwrap_or(&[]).is_empty();
                    } else {
                        more_after = true;
                    }
                    hit_char_cap = true;
                    break;
                }

                let _ = writeln!(body, "{:>6}\t{}", line_num, trimmed);
                last_emitted = line_num;
                collected += 1;

                if collected >= limit {
                    more_after = !reader.fill_buf().unwrap_or(&[]).is_empty();
                    break;
                }
            }

            let start = if !non_empty { 0 } else { offset };
            let end = if !non_empty {
                0
            } else if last_emitted >= start {
                last_emitted
            } else {
                start
            };

            let mut result = String::with_capacity(body.len() + path.len() + 160);
            if total_bytes > 1_048_576 {
                let _ = writeln!(result, "[Lines {start}-{end} in '{path}' ({total_bytes} bytes)]");
            } else {
                let _ = writeln!(result, "[Lines {start}-{end} in '{path}']");
            }
            result.push_str(&body);

            let stopped_early = collected >= limit || hit_char_cap;
            if hit_char_cap {
                let next = end + 1;
                if more_after {
                    let _ = writeln!(
                        result,
                        "\n[Output truncated at {MAX_OUTPUT_CHARS} chars. Re-read with offset={next} to continue.]"
                    );
                } else {
                    let _ = writeln!(
                        result,
                        "\n[Output truncated at {MAX_OUTPUT_CHARS} chars; remaining content of this line omitted.]"
                    );
                }
            } else if stopped_early && more_after {
                let next = end + 1;
                let _ = writeln!(
                    result,
                    "\n[Showing {collected} of more lines. Re-read with offset={next} to continue.]"
                );
            }

            Ok(result)
        })
        .await?
    }
}

#[inline]
fn line_number_prefix_len(line_num: usize) -> usize {
    let digits = if line_num >= 1_000_000 {
        let mut n = line_num;
        let mut d = 0usize;
        while n > 0 {
            n /= 10;
            d += 1;
        }
        d
    } else {
        6
    };
    digits + 1 // right-aligned width (at least 6) + '\t'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_tmp(name: &str, content: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("read_file_tests");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, content).unwrap();
        p
    }

    #[tokio::test]
    async fn reads_full_small_file_with_line_numbers() {
        let p = write_tmp("small.txt", "alpha\nbeta\ngamma\n");
        let out = ReadFileTool
            .execute(json!({"path": p.to_string_lossy()}))
            .await
            .unwrap();
        assert!(out.contains("[Lines 1-3 in"));
        assert!(out.contains("     1\talpha"));
        assert!(out.contains("     2\tbeta"));
        assert!(out.contains("     3\tgamma"));
        // No continuation hint — file fully read.
        assert!(!out.contains("Re-read with offset"));
    }

    #[tokio::test]
    async fn offset_limit_returns_slice() {
        let content: String = (1..=50).map(|i| format!("line {i}\n")).collect();
        let p = write_tmp("slice.txt", &content);
        let out = ReadFileTool
            .execute(json!({"path": p.to_string_lossy(), "offset": 10, "limit": 5}))
            .await
            .unwrap();
        assert!(out.contains("[Lines 10-14 in"));
        assert!(out.contains("    10\tline 10"));
        assert!(out.contains("    14\tline 14"));
        assert!(!out.contains("line 9\n"));
        assert!(!out.contains("line 15"));
        assert!(out.contains("Re-read with offset=15"));
    }

    #[tokio::test]
    async fn default_limit_caps_at_300_with_hint() {
        let content: String = (1..=500).map(|i| format!("line {i}\n")).collect();
        let p = write_tmp("big.txt", &content);
        let out = ReadFileTool
            .execute(json!({"path": p.to_string_lossy()}))
            .await
            .unwrap();
        assert!(out.contains("[Lines 1-300 in"));
        assert!(out.contains("line 300"));
        assert!(!out.contains("line 301"));
        assert!(out.contains("Re-read with offset=301"));
    }

    #[tokio::test]
    async fn continuation_offset_follows_correctly() {
        let content: String = (1..=500).map(|i| format!("line {i}\n")).collect();
        let p = write_tmp("big2.txt", &content);
        let out = ReadFileTool
            .execute(json!({"path": p.to_string_lossy(), "offset": 301, "limit": 300}))
            .await
            .unwrap();
        assert!(out.contains("[Lines 301-500 in"));
        assert!(out.contains("line 500"));
        // Last page — no continuation hint.
        assert!(!out.contains("Re-read with offset"));
    }

    #[tokio::test]
    async fn rejects_binary_nul_bytes() {
        let p = write_tmp("bin.dat", "ab\x00cd\nef\n");
        let res = ReadFileTool
            .execute(json!({"path": p.to_string_lossy()}))
            .await;
        assert!(res.is_err());
        let msg = res.unwrap_err().to_string();
        assert!(msg.contains("binary"));
    }

    #[tokio::test]
    async fn rejects_invalid_utf8() {
        // Invalid UTF-8 sequence (lone continuation byte).
        let dir = std::env::temp_dir().join("read_file_tests");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("bad.txt");
        std::fs::write(&p, b"valid\n\xff\xfe\nmore\n").unwrap();
        let res = ReadFileTool
            .execute(json!({"path": p.to_string_lossy()}))
            .await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn rejects_oversize_file_without_reading() {
        let dir = std::env::temp_dir().join("read_file_tests");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("over_50mb.txt");
        let f = std::fs::File::create(&p).unwrap();
        f.set_len(51 * 1_048_576).unwrap();

        let res = ReadFileTool
            .execute(json!({"path": p.to_string_lossy()}))
            .await;
        assert!(res.is_err());
        let msg = res.unwrap_err().to_string();
        assert!(msg.contains("too large"), "msg={msg}");
    }

    #[tokio::test]
    async fn reads_slice_from_over_1mb_file() {
        use std::fmt::Write;
        let mut content = String::with_capacity(2_300_000);
        for i in 1..=25_000 {
            writeln!(
                &mut content,
                "log_entry_{i:05}: payload=abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ"
            )
            .unwrap();
        }
        assert!(content.len() > 2 * 1_048_576);
        let p = write_tmp("spill_2mb.log", &content);

        let out = ReadFileTool
            .execute(json!({"path": p.to_string_lossy(), "offset": 100, "limit": 50}))
            .await
            .unwrap();
        assert!(out.contains("[Lines 100-149 in"), "out={out}");
        assert!(out.contains("   100\tlog_entry_00100:"));
        assert!(out.contains("   149\tlog_entry_00149:"));
        assert!(!out.contains("log_entry_00099:"));
        assert!(!out.contains("log_entry_00150:"));
        assert!(out.contains("Re-read with offset=150"));
    }

    #[tokio::test]
    async fn reads_over_1mb_file_caps_output_at_128kb() {
        use std::fmt::Write;
        let pad = "x".repeat(250);
        let mut content = String::with_capacity(1_500_000);
        for i in 1..=5_500 {
            writeln!(&mut content, "line_{i:04}_{pad}").unwrap();
        }
        assert!(content.len() > 1_048_576);
        let p = write_tmp("cap_128kb.log", &content);

        let out = ReadFileTool
            .execute(json!({"path": p.to_string_lossy(), "offset": 1, "limit": 2000}))
            .await
            .unwrap();
        assert!(out.len() <= MAX_OUTPUT_CHARS + 512, "len={}", out.len());
        assert!(out.contains("Output truncated at"), "out_tail={}", &out[out.len().saturating_sub(200)..]);
    }

    #[tokio::test]
    async fn rejects_zero_offset() {
        let p = write_tmp("z.txt", "x\n");
        let res = ReadFileTool
            .execute(json!({"path": p.to_string_lossy(), "offset": 0}))
            .await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn empty_file_succeeds_like_other_text_files() {
        let p = write_tmp("empty.txt", "");
        let out = ReadFileTool
            .execute(json!({"path": p.to_string_lossy()}))
            .await
            .unwrap();
        assert_eq!(out, format!("[Lines 0-0 in '{}']\n", p.to_string_lossy()));
    }

    #[tokio::test]
    async fn offset_beyond_end_returns_empty_range() {
        let p = write_tmp("short.txt", "only\none\n");
        let res = ReadFileTool
            .execute(json!({"path": p.to_string_lossy(), "offset": 999}))
            .await;
        // No lines collected and file is non-empty → no error, empty body under header.
        let out = res.unwrap();
        assert!(out.contains("[Lines 999-999 in"));
        assert!(!out.contains("Re-read with offset"));
    }

    #[tokio::test]
    async fn line_numbers_are_right_aligned() {
        let content: String = (1..=1500).map(|i| format!("l{i}\n")).collect();
        let p = write_tmp("aligned.txt", &content);
        let out = ReadFileTool
            .execute(json!({"path": p.to_string_lossy(), "offset": 1000, "limit": 10}))
            .await
            .unwrap();
        assert!(out.contains("  1000\tl1000"));
        assert!(out.contains("  1009\tl1009"));
    }

    #[tokio::test]
    async fn single_huge_line_char_capped() {
        // One line bigger than MAX_OUTPUT_CHARS but file under 1 MB.
        let line = "x".repeat(MAX_OUTPUT_CHARS + 5000);
        let p = write_tmp("oneline.txt", &line);
        let out = ReadFileTool
            .execute(json!({"path": p.to_string_lossy()}))
            .await
            .unwrap();
        assert!(out.contains("[Lines 1-1 in"));
        assert!(out.contains("truncated"));
        // Single-line file: no following lines, so the cap notes omitted
        // line content rather than offering an offset continuation.
        assert!(out.contains("remaining content of this line omitted"));
    }
}
