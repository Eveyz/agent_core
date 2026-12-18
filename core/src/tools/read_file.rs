use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use super::Tool;

/// Maximum file size we will stream from (50 MB). Files larger than 1 MB are
/// streamed line-by-line with `offset`/`limit` rather than loaded whole.
const MAX_FILE_SIZE_BYTES: u64 = 50 * 1_048_576;

/// Files up to 16 MB get an exact total-line count in the header (takes <1ms
/// via buffered raw `\n` byte scan). Larger files skip the full-file line scan
/// to keep streaming O(slice) latency.
const EXACT_LINE_COUNT_MAX_BYTES: u64 = 16 * 1_048_576;

/// Default number of lines returned when neither `limit` nor `end_line` is set.
const MAX_LINES_DEFAULT: usize = 200;

/// Default output byte budget (~8K tokens) when the caller did not explicitly
/// request a larger range via `limit` or `end_line`.
const DEFAULT_OUTPUT_CHARS: usize = 32_000;

/// Hard cap on the returned string length (~128 KB / ~32K tokens, aligned with
/// `hygiene::policy::ACTIVE_READ_MAX_CHARS`) when an explicit range is requested.
const MAX_OUTPUT_CHARS: usize = 128_000;

/// Per-line character cap so minified bundles, lockfiles, or single-line JSON
/// dumps cannot blow tens of thousands of tokens in a single line.
const MAX_LINE_CHARS: usize = 2_000;

/// Maximum number of structural entries returned in `outline=true` mode.
const MAX_OUTLINE_ITEMS: usize = 200;

/// Maximum characters per entry in `outline=true` mode.
const MAX_OUTLINE_LINE_CHARS: usize = 120;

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
        "Read a text file selectively to save tokens. Returns up to 200 lines by default \
with line numbers and exact total line count (`[Lines X-Y of TOTAL in 'path']`). \
For large files, pass `outline=true` first to get a compact symbol/heading map with line \
numbers, then read only the targeted range via `offset` + `end_line` (or `limit`). \
Use `tail=N` to read the last N lines of a log or file. Long lines (>2000 chars) are \
automatically truncated. Each line is formatted as `<number>\\t<content>` — strip the \
leading `N\\t` prefix before using a line as `old_string` for `edit`."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Absolute or workspace-relative path of the file to read"
                },
                "offset": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based line number to start reading from. Default 1."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Maximum number of lines to return. Default 200."
                },
                "end_line": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Optional 1-based inclusive end line. Reads lines offset..=end_line (overrides default limit)."
                },
                "tail": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Read the last N lines of the file (useful for logs/configs). Cannot be combined with offset/end_line/outline."
                },
                "outline": {
                    "type": "boolean",
                    "description": "If true, return only a compact structural outline (functions, structs, classes, headings) with line numbers instead of file body."
                }
            },
            "required": ["path"]
        })
    }

    fn has_static_schema(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let path = args["path"]
            .as_str()
            .context("missing required parameter 'path'")?
            .to_string();

        let outline = args
            .get("outline")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let tail = match args.get("tail") {
            Some(v) if !v.is_null() => {
                Some(v.as_u64().context("'tail' must be a positive integer")? as usize)
            }
            _ => None,
        };
        let explicit_offset = match args.get("offset") {
            Some(v) if !v.is_null() => {
                Some(v.as_u64().context("'offset' must be a positive integer")? as usize)
            }
            _ => None,
        };
        let explicit_limit = match args.get("limit") {
            Some(v) if !v.is_null() => {
                Some(v.as_u64().context("'limit' must be a positive integer")? as usize)
            }
            _ => None,
        };
        let explicit_end_line = match args.get("end_line") {
            Some(v) if !v.is_null() => Some(
                v.as_u64()
                    .context("'end_line' must be a positive integer")? as usize,
            ),
            _ => None,
        };

        if let Some(t) = tail {
            if t == 0 {
                bail!("'tail' must be >= 1");
            }
            if outline || explicit_offset.is_some() || explicit_end_line.is_some() {
                bail!("'tail' cannot be combined with 'offset', 'end_line', or 'outline'");
            }
        }

        let offset = explicit_offset.unwrap_or(1);
        if offset == 0 {
            bail!("'offset' must be >= 1 (1-based line numbers)");
        }
        if let Some(l) = explicit_limit
            && l == 0
        {
            bail!("'limit' must be >= 1");
        }
        if let Some(end) = explicit_end_line {
            if end == 0 {
                bail!("'end_line' must be >= 1");
            }
            if end < offset {
                bail!("'end_line' ({end}) must be >= 'offset' ({offset})");
            }
        }

        let explicit_range = explicit_limit.is_some() || explicit_end_line.is_some();
        let limit = match (explicit_end_line, explicit_limit) {
            (Some(end), Some(lim)) => (end - offset + 1).min(lim),
            (Some(end), None) => end - offset + 1,
            (None, Some(lim)) => lim,
            (None, None) => MAX_LINES_DEFAULT,
        };
        let output_char_cap = if explicit_range {
            MAX_OUTPUT_CHARS
        } else {
            DEFAULT_OUTPUT_CHARS
        };

        let session_id = args.get("_session_id").and_then(|v| v.as_str());
        let prompt_id = args.get("_prompt_id").and_then(|v| v.as_str());
        let working_dir = args.get("_working_dir").and_then(|v| v.as_str());
        let resolved_path =
            crate::paths::resolve_tool_path_for_read(&path, session_id, prompt_id, working_dir);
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

            if outline {
                return read_outline(file, &resolved_path, &path, &resolved_path_str, total_bytes);
            }
            if let Some(tail_lines) = tail {
                let cap = if tail_lines > MAX_LINES_DEFAULT {
                    MAX_OUTPUT_CHARS
                } else {
                    DEFAULT_OUTPUT_CHARS
                };
                return read_tail(file, &path, &resolved_path_str, total_bytes, tail_lines, cap);
            }

            read_slice(
                file,
                &path,
                &resolved_path_str,
                total_bytes,
                offset,
                limit,
                output_char_cap,
            )
        })
        .await?
    }
}

/// Format a single line with right-aligned line number and per-line truncation
/// at `MAX_LINE_CHARS` so pathological minified lines never flood the context.
fn format_line_content<'a>(trimmed: &'a str, scratch: &'a mut String) -> &'a str {
    if trimmed.len() <= MAX_LINE_CHARS {
        return trimmed;
    }
    let total_chars = trimmed.chars().count();
    if total_chars <= MAX_LINE_CHARS {
        return trimmed;
    }
    let end_byte = trimmed
        .char_indices()
        .nth(MAX_LINE_CHARS)
        .map(|(i, _)| i)
        .unwrap_or(trimmed.len());
    scratch.clear();
    scratch.push_str(&trimmed[..end_byte]);
    let _ = write!(scratch, "... [line truncated, {total_chars} chars total]");
    scratch.as_str()
}

/// Read lines `[offset .. offset + limit)` with exact total-line count (for files
/// <= 16 MB), per-line truncation, and adaptive output byte cap.
fn read_slice(
    file: std::fs::File,
    display_path: &str,
    resolved_path_str: &str,
    total_bytes: u64,
    offset: usize,
    limit: usize,
    output_char_cap: usize,
) -> Result<String> {
    let mut reader = BufReader::with_capacity(READ_BUF_CAPACITY, file);
    let mut line_num: usize = 0;
    let mut non_empty = false;
    let mut skip_last_byte = b'\n';

    // Fast byte-level line skip before `offset`: scans raw `\n` directly in
    // the 64 KB buffer without per-line UTF-8 decoding or Vec allocation.
    while line_num + 1 < offset {
        let buf = reader
            .fill_buf()
            .with_context(|| format!("failed to read file: {resolved_path_str}"))?;
        if buf.is_empty() {
            if non_empty && skip_last_byte != b'\n' {
                line_num += 1;
            }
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
                skip_last_byte = b'\n';
            } else {
                skip_last_byte = *buf.last().unwrap();
                consumed = buf.len();
            }
        }
        reader.consume(consumed);
    }

    let est_cap = (total_bytes as usize)
        .min(output_char_cap)
        .min(limit.saturating_mul(96).saturating_add(256));
    let mut body = String::with_capacity(est_cap);
    let mut collected: usize = 0;
    let mut last_emitted: usize = 0;
    let mut hit_char_cap = false;
    let mut more_after = false;
    let mut raw_line = Vec::with_capacity(256);
    let mut trunc_scratch = String::new();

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
        let display_line = format_line_content(trimmed, &mut trunc_scratch);

        let prefix_len = line_number_prefix_len(line_num);
        let line_out_len = prefix_len + display_line.len() + 1;

        if body.len() + line_out_len > output_char_cap {
            if body.is_empty() {
                let budget = output_char_cap.saturating_sub(prefix_len + 1);
                let end_byte = floor_char_boundary(display_line, budget);
                let _ = writeln!(body, "{:>6}\t{}", line_num, &display_line[..end_byte]);
                last_emitted = line_num;
                collected += 1;
                more_after = !reader.fill_buf().unwrap_or(&[]).is_empty();
            } else {
                more_after = true;
            }
            hit_char_cap = true;
            break;
        }

        let _ = writeln!(body, "{:>6}\t{}", line_num, display_line);
        last_emitted = line_num;
        collected += 1;

        if collected >= limit {
            more_after = !reader.fill_buf().unwrap_or(&[]).is_empty();
            break;
        }
    }

    // Compute exact total line count for files <= 16 MB by scanning remaining
    // raw `\n` bytes (fast ~10 GB/s pass, <1ms on typical source files).
    let total_lines: Option<usize> = if !non_empty {
        Some(0)
    } else if !more_after {
        // Reached EOF: `line_num` is exact unless offset jumped past a trailing non-NL line.
        Some(line_num)
    } else if total_bytes <= EXACT_LINE_COUNT_MAX_BYTES {
        let mut remaining_lines = 0usize;
        let mut last_byte = b'\n';
        let mut saw_any = false;
        loop {
            let buf = reader
                .fill_buf()
                .with_context(|| format!("failed to read file: {resolved_path_str}"))?;
            if buf.is_empty() {
                break;
            }
            saw_any = true;
            last_byte = *buf.last().unwrap();
            remaining_lines += buf.iter().filter(|&&b| b == b'\n').count();
            let n = buf.len();
            reader.consume(n);
        }
        if saw_any && last_byte != b'\n' {
            remaining_lines += 1;
        }
        // If we broke mid-loop because a single line didn't fit `body` and we had
        // already incremented `line_num` for that unsent line, count it cleanly.
        let base_lines = if hit_char_cap && last_emitted < line_num {
            line_num
        } else {
            line_num
        };
        Some(base_lines + remaining_lines)
    } else {
        None
    };

    let start = if !non_empty { 0 } else { offset };
    let end = if !non_empty {
        0
    } else if last_emitted >= start {
        last_emitted
    } else {
        start
    };

    let mut result = String::with_capacity(body.len() + display_path.len() + 200);
    match (total_lines, total_bytes > 1_048_576) {
        (Some(total), true) => {
            let _ = writeln!(
                result,
                "[Lines {start}-{end} of {total} in '{display_path}' ({total_bytes} bytes)]"
            );
        }
        (Some(total), false) => {
            let _ = writeln!(
                result,
                "[Lines {start}-{end} of {total} in '{display_path}']"
            );
        }
        (None, _) => {
            let _ = writeln!(
                result,
                "[Lines {start}-{end} in '{display_path}' ({total_bytes} bytes)]"
            );
        }
    }
    result.push_str(&body);

    let stopped_early = collected >= limit || hit_char_cap;
    if hit_char_cap {
        let next = end + 1;
        if more_after {
            let rem_note = total_lines
                .map(|t| format!(" ({} lines remain)", t.saturating_sub(end)))
                .unwrap_or_default();
            let _ = writeln!(
                result,
                "\n[Output truncated at {output_char_cap} chars{rem_note}. Re-read with offset={next} to continue, or use grep / read_file(outline=true) to jump directly.]"
            );
        } else {
            let _ = writeln!(
                result,
                "\n[Output truncated at {output_char_cap} chars; remaining content of this line omitted.]"
            );
        }
    } else if stopped_early && more_after {
        let next = end + 1;
        match total_lines {
            Some(total) => {
                let remaining = total.saturating_sub(end);
                if remaining > MAX_LINES_DEFAULT {
                    let _ = writeln!(
                        result,
                        "\n[Showing {collected} of {total} lines ({remaining} more lines remain). Prefer grep or read_file(outline=true) to jump to a section, or re-read with offset={next} to continue.]"
                    );
                } else {
                    let _ = writeln!(
                        result,
                        "\n[Showing {collected} of {total} lines ({remaining} more lines remain). Re-read with offset={next} to continue.]"
                    );
                }
            }
            None => {
                let _ = writeln!(
                    result,
                    "\n[Showing {collected} of more lines. Re-read with offset={next} to continue.]"
                );
            }
        }
    }

    Ok(result)
}

/// Read the last `tail_lines` lines of a file.
/// For files <= 16 MB, streams cleanly with exact 1-based line numbers; for huge
/// files (> 16 MB), seeks backwards from EOF in 64 KB chunks so tailing a 40 MB
/// log reads only ~64 KB.
fn read_tail(
    mut file: std::fs::File,
    display_path: &str,
    resolved_path_str: &str,
    total_bytes: u64,
    tail_lines: usize,
    output_char_cap: usize,
) -> Result<String> {
    if total_bytes == 0 {
        return Ok(format!("[Lines 0-0 of 0 in '{display_path}']\n"));
    }

    // Binary probe on the opening 8 KB regardless of seek path.
    {
        let probe_len = (total_bytes as usize).min(8192);
        let mut probe = vec![0u8; probe_len];
        let n = file
            .read(&mut probe)
            .with_context(|| format!("failed to read file: {resolved_path_str}"))?;
        if probe[..n].contains(&0u8) {
            bail!(
                "File appears to be binary (contains NUL bytes). read_file only handles text files."
            );
        }
        file.seek(SeekFrom::Start(0))?;
    }

    let (lines_with_nums, total_lines): (Vec<(Option<usize>, String)>, Option<usize>) =
        if total_bytes <= EXACT_LINE_COUNT_MAX_BYTES {
            let mut reader = BufReader::with_capacity(READ_BUF_CAPACITY, file);
            let mut ring: VecDeque<(usize, Vec<u8>)> =
                VecDeque::with_capacity(tail_lines.min(1024) + 1);
            let mut total = 0usize;
            let mut raw = Vec::with_capacity(256);
            loop {
                raw.clear();
                let n = reader
                    .read_until(b'\n', &mut raw)
                    .with_context(|| format!("failed to read file: {resolved_path_str}"))?;
                if n == 0 {
                    break;
                }
                if raw.contains(&0u8) {
                    bail!(
                        "File appears to be binary (contains NUL bytes). read_file only handles text files."
                    );
                }
                total += 1;
                if ring.len() == tail_lines {
                    ring.pop_front();
                }
                ring.push_back((total, raw.clone()));
            }
            let mut decoded = Vec::with_capacity(ring.len());
            for (ln, bytes) in ring {
                let s = std::str::from_utf8(&bytes).with_context(|| {
                    format!("failed to read file as UTF-8: {resolved_path_str}")
                })?;
                let trimmed = s.strip_suffix('\n').unwrap_or(s);
                let trimmed = trimmed.strip_suffix('\r').unwrap_or(trimmed);
                decoded.push((Some(ln), trimmed.to_string()));
            }
            (decoded, Some(total))
        } else {
            // Large file (> 16 MB): seek backwards from EOF in 64 KB chunks until
            // we accumulate `tail_lines` lines (bounded to 2 MB tail scan).
            const MAX_TAIL_SCAN_BYTES: u64 = 2 * 1_048_576;
            let mut pos = total_bytes;
            let mut chunks: Vec<Vec<u8>> = Vec::new();
            let mut newlines = 0usize;
            let mut scanned = 0u64;
            while pos > 0 && newlines <= tail_lines && scanned < MAX_TAIL_SCAN_BYTES {
                let step = (pos).min(READ_BUF_CAPACITY as u64);
                pos -= step;
                file.seek(SeekFrom::Start(pos))?;
                let mut buf = vec![0u8; step as usize];
                file.read_exact(&mut buf)?;
                if buf.contains(&0u8) {
                    bail!(
                        "File appears to be binary (contains NUL bytes). read_file only handles text files."
                    );
                }
                newlines += buf.iter().filter(|&&b| b == b'\n').count();
                scanned += step;
                chunks.push(buf);
            }
            chunks.reverse();
            let mut combined = Vec::with_capacity(scanned as usize);
            for c in chunks {
                combined.extend_from_slice(&c);
            }
            // Drop partial leading line if we started mid-file.
            let slice = if pos > 0 {
                if let Some(first_nl) = combined.iter().position(|&b| b == b'\n') {
                    &combined[first_nl + 1..]
                } else {
                    &combined[..]
                }
            } else {
                &combined[..]
            };
            let text = String::from_utf8_lossy(slice);
            let all: Vec<&str> = text.lines().collect();
            let start_idx = all.len().saturating_sub(tail_lines);
            let decoded = all[start_idx..]
                .iter()
                .map(|l| (None, (*l).to_string()))
                .collect();
            (decoded, None)
        };

    let mut body = String::with_capacity(output_char_cap.min(lines_with_nums.len() * 96 + 128));
    let mut scratch = String::new();
    let mut emitted_start: Option<usize> = None;
    let mut emitted_end: Option<usize> = None;
    let mut emitted_count = 0usize;
    let mut truncated_front = false;

    // Emit from the tail backwards if char cap is exceeded so the very latest
    // lines are always preserved.
    let mut formatted_lines: Vec<(Option<usize>, String)> =
        Vec::with_capacity(lines_with_nums.len());
    for (ln, line) in lines_with_nums {
        let disp = format_line_content(&line, &mut scratch);
        let formatted = match ln {
            Some(n) => format!("{:>6}\t{}\n", n, disp),
            None => format!("{disp}\n"),
        };
        formatted_lines.push((ln, formatted));
    }

    let mut total_chars = 0usize;
    let mut keep_from = formatted_lines.len();
    for idx in (0..formatted_lines.len()).rev() {
        let len = formatted_lines[idx].1.len();
        if total_chars + len > output_char_cap && keep_from < formatted_lines.len() {
            truncated_front = true;
            break;
        }
        total_chars += len;
        keep_from = idx;
    }

    for (ln, line) in &formatted_lines[keep_from..] {
        if emitted_start.is_none() {
            emitted_start = *ln;
        }
        emitted_end = *ln;
        body.push_str(line);
        emitted_count += 1;
    }

    let mut result = String::with_capacity(body.len() + display_path.len() + 180);
    match (emitted_start, emitted_end, total_lines) {
        (Some(s), Some(e), Some(total)) => {
            if total_bytes > 1_048_576 {
                let _ = writeln!(
                    result,
                    "[Lines {s}-{e} of {total} in '{display_path}' (tail, {total_bytes} bytes)]"
                );
            } else {
                let _ = writeln!(
                    result,
                    "[Lines {s}-{e} of {total} in '{display_path}' (tail)]"
                );
            }
        }
        _ => {
            let _ = writeln!(
                result,
                "[Last {emitted_count} lines in '{display_path}' ({total_bytes} bytes)]"
            );
        }
    }
    if truncated_front {
        let _ = writeln!(
            result,
            "[... earlier tail lines omitted to stay within {output_char_cap} chars]"
        );
    }
    result.push_str(&body);
    Ok(result)
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum OutlineLang {
    Rust,
    TsJs,
    Python,
    Go,
    JvmCSharpSwift,
    CCpp,
    Markdown,
    TomlIni,
    Yaml,
    Json,
    Generic,
}

fn detect_outline_lang(path: &Path) -> OutlineLang {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("rs") => OutlineLang::Rust,
        Some("ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts") => OutlineLang::TsJs,
        Some("py" | "pyi") => OutlineLang::Python,
        Some("go") => OutlineLang::Go,
        Some("java" | "kt" | "kts" | "cs" | "swift" | "scala") => OutlineLang::JvmCSharpSwift,
        Some("c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh") => OutlineLang::CCpp,
        Some("md" | "mdx" | "markdown") => OutlineLang::Markdown,
        Some("toml" | "ini" | "cfg") => OutlineLang::TomlIni,
        Some("yml" | "yaml") => OutlineLang::Yaml,
        Some("json") => OutlineLang::Json,
        _ => OutlineLang::Generic,
    }
}

/// Extract a compact structural skeleton (symbols / declarations / headings with
/// 1-based line numbers) so the model can navigate large files with 10x–50x
/// fewer tokens before reading only the targeted slice.
fn read_outline(
    file: std::fs::File,
    resolved_path: &Path,
    display_path: &str,
    resolved_path_str: &str,
    total_bytes: u64,
) -> Result<String> {
    if total_bytes == 0 {
        return Ok(format!("[Outline of '{display_path}' (0 lines)]\n"));
    }

    let lang = detect_outline_lang(resolved_path);
    let mut reader = BufReader::with_capacity(READ_BUF_CAPACITY, file);
    let mut raw_line = Vec::with_capacity(256);
    let mut line_num = 0usize;
    let mut items: Vec<(usize, String)> = Vec::new();
    let mut total_symbols = 0usize;
    let mut in_md_fence = false;

    loop {
        raw_line.clear();
        let n = reader
            .read_until(b'\n', &mut raw_line)
            .with_context(|| format!("failed to read file: {resolved_path_str}"))?;
        if n == 0 {
            break;
        }
        if raw_line.contains(&0u8) {
            bail!(
                "File appears to be binary (contains NUL bytes). read_file only handles text files."
            );
        }
        let line_str = std::str::from_utf8(&raw_line)
            .with_context(|| format!("failed to read file as UTF-8: {resolved_path_str}"))?;
        line_num += 1;

        let line = line_str
            .strip_suffix('\n')
            .unwrap_or(line_str)
            .trim_end_matches('\r');

        if lang == OutlineLang::Markdown {
            let trimmed = line.trim_start();
            if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                in_md_fence = !in_md_fence;
                continue;
            }
            if in_md_fence {
                continue;
            }
        }

        if let Some(summary) = extract_outline_entry(lang, line) {
            total_symbols += 1;
            if items.len() < MAX_OUTLINE_ITEMS {
                items.push((line_num, summary));
            }
        }
    }

    let mut out = String::with_capacity(items.len() * 64 + 256);
    if items.is_empty() {
        let _ = writeln!(
            out,
            "[Outline of '{display_path}' ({line_num} lines, {total_bytes} bytes): no structural symbols detected. Use read_file with offset/limit or tail.]"
        );
        return Ok(out);
    }

    let _ = writeln!(
        out,
        "[Outline of '{display_path}' ({line_num} lines, {total_bytes} bytes) — {total_symbols} symbols]"
    );
    for (ln, text) in &items {
        let _ = writeln!(out, "{:>6}\t{}", ln, text);
    }
    if total_symbols > items.len() {
        let _ = writeln!(
            out,
            "\n[... showing first {} of {} symbols; use grep to search specific names.]",
            items.len(),
            total_symbols
        );
    }
    let _ = writeln!(
        out,
        "\n[Use read_file(path=\"{display_path}\", offset=START, end_line=END) to read specific sections.]"
    );
    Ok(out)
}

fn extract_outline_entry(lang: OutlineLang, line: &str) -> Option<String> {
    let indent = line
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    let matched = match lang {
        OutlineLang::Rust => {
            if indent > 8 || trimmed.starts_with("//") || trimmed.starts_with('*') {
                false
            } else if trimmed == "#[cfg(test)]" {
                true
            } else {
                let s = strip_rust_visibility(trimmed);
                s.starts_with("fn ")
                    || s.starts_with("async fn ")
                    || s.starts_with("unsafe fn ")
                    || s.starts_with("const fn ")
                    || s.starts_with("struct ")
                    || s.starts_with("enum ")
                    || s.starts_with("trait ")
                    || s.starts_with("unsafe trait ")
                    || s.starts_with("impl ")
                    || s.starts_with("impl<")
                    || s.starts_with("mod ")
                    || (indent == 0
                        && (s.starts_with("type ")
                            || s.starts_with("const ")
                            || s.starts_with("static ")
                            || s.starts_with("macro_rules!")))
            }
        }
        OutlineLang::TsJs => {
            if indent > 4 || trimmed.starts_with("//") || trimmed.starts_with('*') {
                false
            } else {
                let s = trimmed
                    .strip_prefix("export default ")
                    .or_else(|| trimmed.strip_prefix("export "))
                    .unwrap_or(trimmed);
                let s = s.strip_prefix("declare ").unwrap_or(s);
                s.starts_with("function ")
                    || s.starts_with("async function ")
                    || s.starts_with("class ")
                    || s.starts_with("abstract class ")
                    || s.starts_with("interface ")
                    || s.starts_with("type ")
                    || s.starts_with("enum ")
                    || (indent == 0
                        && s.starts_with("const ")
                        && (s.contains("=>")
                            || s.contains("= function")
                            || s.contains("= memo(")
                            || s.contains("= forwardRef(")
                            || s.contains("= createSlice(")
                            || s.contains("= createAsyncThunk(")))
            }
        }
        OutlineLang::Python => {
            indent <= 4
                && (trimmed.starts_with("class ")
                    || trimmed.starts_with("def ")
                    || trimmed.starts_with("async def "))
        }
        OutlineLang::Go => {
            indent == 0
                && (trimmed.starts_with("package ")
                    || trimmed.starts_with("func ")
                    || trimmed.starts_with("type "))
        }
        OutlineLang::JvmCSharpSwift => {
            if indent > 4 || trimmed.starts_with("//") || trimmed.starts_with('*') {
                false
            } else {
                let has_decl = [
                    "class ",
                    "interface ",
                    "enum ",
                    "struct ",
                    "protocol ",
                    "extension ",
                    "record ",
                    "object ",
                    "func ",
                    "fun ",
                ]
                .iter()
                .any(|kw| trimmed.starts_with(kw) || trimmed.contains(&format!(" {kw}")));
                has_decl && !trimmed.ends_with(';')
            }
        }
        OutlineLang::CCpp => {
            if indent > 4 || trimmed.starts_with("//") || trimmed.starts_with('*') {
                false
            } else {
                trimmed.starts_with("struct ")
                    || trimmed.starts_with("class ")
                    || trimmed.starts_with("enum ")
                    || trimmed.starts_with("namespace ")
                    || trimmed.starts_with("typedef ")
                    || (indent == 0
                        && trimmed.contains('(')
                        && !trimmed.starts_with('#')
                        && !trimmed.starts_with("if")
                        && !trimmed.starts_with("for")
                        && !trimmed.starts_with("while")
                        && !trimmed.starts_with("switch")
                        && !trimmed.starts_with("return")
                        && !trimmed.ends_with(';'))
            }
        }
        OutlineLang::Markdown => {
            trimmed.starts_with("# ")
                || trimmed.starts_with("## ")
                || trimmed.starts_with("### ")
                || trimmed.starts_with("#### ")
        }
        OutlineLang::TomlIni => indent == 0 && trimmed.starts_with('[') && trimmed.ends_with(']'),
        OutlineLang::Yaml => {
            indent == 0
                && !trimmed.starts_with('#')
                && !trimmed.starts_with('-')
                && trimmed.contains(':')
        }
        OutlineLang::Json => indent <= 2 && trimmed.starts_with('"') && trimmed.contains("\":"),
        OutlineLang::Generic => {
            indent <= 4
                && (trimmed.starts_with("fn ")
                    || trimmed.starts_with("pub fn ")
                    || trimmed.starts_with("func ")
                    || trimmed.starts_with("function ")
                    || trimmed.starts_with("def ")
                    || trimmed.starts_with("class ")
                    || trimmed.starts_with("struct ")
                    || trimmed.starts_with("enum ")
                    || trimmed.starts_with("interface ")
                    || trimmed.starts_with("impl ")
                    || trimmed.starts_with("# ")
                    || trimmed.starts_with("## "))
        }
    };

    if !matched {
        return None;
    }

    // Keep slight indentation (max 2 spaces) so methods inside `impl`/`class`
    // remain visually nested under their parent container.
    let clean = trimmed.trim_end_matches('{').trim_end();
    let prefix = if indent > 0 { "  " } else { "" };
    let mut s = format!("{prefix}{clean}");
    if s.len() > MAX_OUTLINE_LINE_CHARS {
        let end = floor_char_boundary(&s, MAX_OUTLINE_LINE_CHARS);
        s.truncate(end);
        s.push_str("...");
    }
    Some(s)
}

fn strip_rust_visibility(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix("pub ") {
        return rest;
    }
    if let Some(rest) = s.strip_prefix("pub(")
        && let Some(close) = rest.find(") ")
    {
        return &rest[close + 2..];
    }
    s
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
        assert!(out.contains("[Lines 1-3 of 3 in"), "out={out}");
        assert!(out.contains("     1\talpha"));
        assert!(out.contains("     2\tbeta"));
        assert!(out.contains("     3\tgamma"));
        // No continuation hint — file fully read.
        assert!(!out.contains("offset="));
    }

    #[tokio::test]
    async fn offset_limit_returns_slice() {
        let content: String = (1..=50).map(|i| format!("line {i}\n")).collect();
        let p = write_tmp("slice.txt", &content);
        let out = ReadFileTool
            .execute(json!({"path": p.to_string_lossy(), "offset": 10, "limit": 5}))
            .await
            .unwrap();
        assert!(out.contains("[Lines 10-14 of 50 in"), "out={out}");
        assert!(out.contains("    10\tline 10"));
        assert!(out.contains("    14\tline 14"));
        assert!(!out.contains("line 9\n"));
        assert!(!out.contains("line 15"));
        assert!(out.contains("offset=15"), "out={out}");
        assert!(out.contains("36 more lines remain"), "out={out}");
    }

    #[tokio::test]
    async fn default_limit_caps_at_200_with_total_and_outline_hint() {
        let content: String = (1..=500).map(|i| format!("line {i}\n")).collect();
        let p = write_tmp("big.txt", &content);
        let out = ReadFileTool
            .execute(json!({"path": p.to_string_lossy()}))
            .await
            .unwrap();
        assert!(out.contains("[Lines 1-200 of 500 in"), "out={out}");
        assert!(out.contains("line 200"));
        assert!(!out.contains("line 201"));
        assert!(out.contains("offset=201"), "out={out}");
        assert!(
            out.contains("outline=true"),
            "large remainder should suggest outline: {out}"
        );
    }

    #[tokio::test]
    async fn continuation_offset_follows_correctly() {
        let content: String = (1..=500).map(|i| format!("line {i}\n")).collect();
        let p = write_tmp("big2.txt", &content);
        let out = ReadFileTool
            .execute(json!({"path": p.to_string_lossy(), "offset": 301, "limit": 300}))
            .await
            .unwrap();
        assert!(out.contains("[Lines 301-500 of 500 in"), "out={out}");
        assert!(out.contains("line 500"));
        // Last page — no continuation hint.
        assert!(!out.contains("offset="));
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
        assert!(out.contains("[Lines 100-149 of 25000 in"), "out={out}");
        assert!(out.contains("   100\tlog_entry_00100:"));
        assert!(out.contains("   149\tlog_entry_00149:"));
        assert!(!out.contains("log_entry_00099:"));
        assert!(!out.contains("log_entry_00150:"));
        assert!(out.contains("offset=150"), "out={out}");
    }

    #[tokio::test]
    async fn reads_over_1mb_file_caps_output_at_128kb_when_explicit_limit() {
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
        assert!(
            out.contains("Output truncated at"),
            "out_tail={}",
            &out[out.len().saturating_sub(200)..]
        );
    }

    #[tokio::test]
    async fn default_read_uses_tighter_32kb_cap_for_token_savings() {
        use std::fmt::Write;
        let pad = "a".repeat(400);
        let mut content = String::with_capacity(90_000);
        for i in 1..=200 {
            writeln!(&mut content, "row_{i:03}_{pad}").unwrap();
        }
        let p = write_tmp("default_32kb_cap.txt", &content);

        let out = ReadFileTool
            .execute(json!({"path": p.to_string_lossy()}))
            .await
            .unwrap();
        assert!(
            out.len() <= DEFAULT_OUTPUT_CHARS + 512,
            "default read should cap near 32 KB, got {}",
            out.len()
        );
        assert!(out.contains("Output truncated at 32000 chars"), "out={out}");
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
        assert_eq!(
            out,
            format!("[Lines 0-0 of 0 in '{}']\n", p.to_string_lossy())
        );
    }

    #[tokio::test]
    async fn offset_beyond_end_returns_empty_range() {
        let p = write_tmp("short.txt", "only\none");
        let res = ReadFileTool
            .execute(json!({"path": p.to_string_lossy(), "offset": 999}))
            .await;
        // No lines collected and file is non-empty → no error, empty body under header.
        let out = res.unwrap();
        assert!(out.contains("[Lines 999-999 of 2 in"), "out={out}");
        assert!(!out.contains("offset="));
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
    async fn single_huge_line_truncated_at_per_line_cap() {
        // One minified line much larger than MAX_LINE_CHARS should be capped per line
        // instead of dumping 32K–128K chars of minified data into context.
        let line = "x".repeat(MAX_OUTPUT_CHARS + 5000);
        let p = write_tmp("oneline.txt", &line);
        let out = ReadFileTool
            .execute(json!({"path": p.to_string_lossy()}))
            .await
            .unwrap();
        assert!(out.contains("[Lines 1-1 of 1 in"), "out={out}");
        assert!(
            out.contains("[line truncated, 133000 chars total]"),
            "out={out}"
        );
        assert!(out.len() < MAX_LINE_CHARS + 300, "len={}", out.len());
    }

    #[tokio::test]
    async fn end_line_reads_exact_inclusive_range_and_validates_bounds() {
        let content: String = (1..=30).map(|i| format!("item {i}\n")).collect();
        let p = write_tmp("range.txt", &content);

        let out = ReadFileTool
            .execute(json!({"path": p.to_string_lossy(), "offset": 5, "end_line": 8}))
            .await
            .unwrap();
        assert!(out.contains("[Lines 5-8 of 30 in"), "out={out}");
        assert!(out.contains("     5\titem 5"));
        assert!(out.contains("     8\titem 8"));
        assert!(!out.contains("item 4"));
        assert!(!out.contains("item 9"));

        let bad = ReadFileTool
            .execute(json!({"path": p.to_string_lossy(), "offset": 10, "end_line": 5}))
            .await;
        assert!(bad.is_err());
    }

    #[tokio::test]
    async fn tail_reads_last_n_lines_with_exact_numbers() {
        let content: String = (1..=120).map(|i| format!("log {i}\n")).collect();
        let p = write_tmp("server.log", &content);

        let out = ReadFileTool
            .execute(json!({"path": p.to_string_lossy(), "tail": 5}))
            .await
            .unwrap();
        assert!(out.contains("[Lines 116-120 of 120 in"), "out={out}");
        assert!(out.contains("(tail)"));
        assert!(out.contains("   116\tlog 116"));
        assert!(out.contains("   120\tlog 120"));
        assert!(!out.contains("log 115"));

        // Mutually exclusive with offset/end_line/outline
        let conflict = ReadFileTool
            .execute(json!({"path": p.to_string_lossy(), "tail": 5, "offset": 1}))
            .await;
        assert!(conflict.is_err());
    }

    #[tokio::test]
    async fn outline_extracts_rust_ts_and_markdown_symbols_compactly() {
        let rs = "\
use std::io;

pub struct Engine {
    x: usize,
}

impl Engine {
    pub fn new() -> Self {
        Self { x: 0 }
    }

    async fn run(&mut self) {
        // body
    }
}
";
        let p_rs = write_tmp("sample_outline.rs", rs);
        let out_rs = ReadFileTool
            .execute(json!({"path": p_rs.to_string_lossy(), "outline": true}))
            .await
            .unwrap();
        assert!(out_rs.contains("3\tpub struct Engine"), "out={out_rs}");
        assert!(out_rs.contains("7\timpl Engine"), "out={out_rs}");
        assert!(out_rs.contains("8\t  pub fn new() -> Self"), "out={out_rs}");
        assert!(
            out_rs.contains("12\t  async fn run(&mut self)"),
            "out={out_rs}"
        );
        assert!(
            !out_rs.contains("Self { x: 0 }"),
            "outline should omit bodies"
        );

        let md = "# Top\nIntro\n```bash\n# not a heading\n```\n## Section Two\nText\n";
        let p_md = write_tmp("sample_outline.md", md);
        let out_md = ReadFileTool
            .execute(json!({"path": p_md.to_string_lossy(), "outline": true}))
            .await
            .unwrap();
        assert!(out_md.contains("1\t# Top"), "out={out_md}");
        assert!(out_md.contains("6\t## Section Two"), "out={out_md}");
        assert!(
            !out_md.contains("# not a heading"),
            "must ignore fenced code blocks: {out_md}"
        );
    }
}
