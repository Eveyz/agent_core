use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// A runnable script provided by a skill.
///
/// Declared in the skill's SKILL.md frontmatter under `scripts:`.
/// Each script becomes a registered tool named `skill.<skill_name>.<script_name>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScriptEntry {
    /// Short name — forms part of the tool name: `skill.<skill>.<name>`.
    pub name: String,

    /// LLM-facing description of what this script does.
    pub description: String,

    /// Path to the script relative to the skill directory (e.g. `scripts/deploy.sh`).
    /// Must be inside the skill directory — validated at load time.
    pub file: String,

    /// Per-script timeout in seconds (default: 60, capped at 600).
    #[serde(default = "default_script_timeout")]
    pub timeout_secs: u64,

    /// JSON Schema for the parameters this script accepts.
    /// Converted to CLI flags (`--key value`, `--flag`) at execution time.
    #[serde(default)]
    pub schema: Value,
}

fn default_script_timeout() -> u64 {
    60
}

/// Full skill manifest — parsed from SKILL.md frontmatter.
///
/// Format:
/// ```markdown
/// ---
/// name: my-skill
/// description: What this skill does
/// version: "1.0"
/// triggers: [rust, refactor]
/// tags: [rust, patterns]
/// read_when: [Editing Rust files, User asks about refactoring]
/// requires: []
/// provides_tools: []
/// allowed-tools: [read_file, grep]
/// disable-model-invocation: false
/// user-invocable: true
/// priority: 10
/// scripts:
///   - name: deploy
///     description: "Deploy the app"
///     file: scripts/deploy.sh
///     timeout_secs: 120
///     schema: '{"type": "object", "properties": {"env": {"type": "string"}}}'
/// ---
/// # Skill content here...
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillManifest {
    pub name: String,
    pub description: String,

    /// Version string for tracking updates.
    #[serde(default = "default_version")]
    pub version: String,

    /// Keywords/phrases that auto-trigger this skill.
    #[serde(default)]
    pub triggers: Vec<String>,

    /// Tags for categorization.
    #[serde(default)]
    pub tags: Vec<String>,

    /// Conditions under which this skill should be loaded.
    /// These are checked against the user's message and context.
    #[serde(default)]
    pub read_when: Vec<String>,

    /// Names of other skills this one depends on.
    #[serde(default)]
    pub requires: Vec<String>,

    /// Legacy/declarative tool names this skill provides.
    #[serde(default)]
    pub provides_tools: Vec<String>,

    /// Optional tool allowlist hint from Agent Skills / Claude Code spec (`allowed-tools`).
    #[serde(default, alias = "allowed-tools")]
    pub allowed_tools: Vec<String>,

    /// When true (`disable-model-invocation: true`), the skill is hidden from
    /// auto-triggering and model-initiated `skill_load`; only explicit user
    /// `@skill:<name>` mentions may activate it.
    #[serde(default, alias = "disable-model-invocation")]
    pub disable_model_invocation: bool,

    /// Whether users may explicitly invoke this skill (`user-invocable`, default true).
    #[serde(default = "default_user_invocable", alias = "user-invocable")]
    pub user_invocable: bool,

    /// Priority: higher = loaded first, shown higher in catalog.
    #[serde(default)]
    pub priority: u32,

    /// Path to the skill's content file (body after frontmatter).
    #[serde(default)]
    pub content_path: PathBuf,

    /// Runnable scripts provided by this skill.
    /// Invoked via `skill_run_script(skill, script, args)`.
    #[serde(default)]
    pub scripts: Vec<ScriptEntry>,
}

fn default_version() -> String {
    "1.0".to_string()
}

fn default_user_invocable() -> bool {
    true
}

impl Default for SkillManifest {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            version: default_version(),
            triggers: Vec::new(),
            tags: Vec::new(),
            read_when: Vec::new(),
            requires: Vec::new(),
            provides_tools: Vec::new(),
            allowed_tools: Vec::new(),
            disable_model_invocation: false,
            user_invocable: true,
            priority: 0,
            content_path: PathBuf::new(),
            scripts: Vec::new(),
        }
    }
}

/// Extract YAML frontmatter and markdown body using strict line-boundary `---`
/// delimiters (handles UTF-8 BOM and CRLF). Never splits on `---` embedded
/// inside a scalar value.
pub(crate) fn split_frontmatter(content: &str) -> Option<(&str, &str)> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let first_nl = content.find('\n')?;
    let first_line = content[..first_nl].trim();
    if first_line != "---" {
        return None;
    }

    let rest_start = first_nl + 1;
    let rest = &content[rest_start..];
    let mut offset = 0usize;
    for raw_line in rest.split_inclusive('\n') {
        let line_trimmed = raw_line.trim();
        if line_trimmed == "---" || line_trimmed == "..." {
            let fm = rest[..offset].trim();
            let body = rest[offset + raw_line.len()..].trim();
            return Some((fm, body));
        }
        offset += raw_line.len();
    }
    None
}

/// Case-insensitive match enforcing ASCII alphanumeric word boundaries on
/// whichever end(s) of `needle` start/end with an ASCII alphanumeric char.
///
/// - Prevents `"ui"` from matching `"build"`, `"git"` from matching `"digital"`,
///   `"api"` from matching `"rapid"`, `"go"` from matching `"google"`.
/// - Still matches `"rust"` inside `"帮我用rust写代码"` because CJK characters
///   are not ASCII alphanumeric, and matches pure CJK phrases naturally.
pub(crate) fn contains_term_with_boundary(haystack_lower: &str, needle_lower: &str) -> bool {
    let needle_lower = needle_lower.trim();
    if needle_lower.is_empty() {
        return false;
    }

    let first_is_alnum = needle_lower
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric());
    let last_is_alnum = needle_lower
        .chars()
        .last()
        .is_some_and(|c| c.is_ascii_alphanumeric());

    let mut search_from = 0usize;
    while let Some(rel) = haystack_lower[search_from..].find(needle_lower) {
        let start = search_from + rel;
        let end = start + needle_lower.len();

        let start_ok = !first_is_alnum
            || haystack_lower[..start]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_ascii_alphanumeric());

        let end_ok = !last_is_alnum
            || haystack_lower[end..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_ascii_alphanumeric());

        if start_ok && end_ok {
            return true;
        }

        // Advance past the current character to check later occurrences
        // (e.g. "digital git" — skip "digital", match "git").
        let next_step = haystack_lower[start..]
            .chars()
            .next()
            .map_or(1, char::len_utf8);
        search_from = start + next_step;
    }

    false
}

impl SkillManifest {
    pub fn from_file(path: &std::path::Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)?;
        Self::from_markdown(&content, path)
    }

    fn from_markdown(content: &str, file_path: &std::path::Path) -> Result<Self> {
        let stripped = content.strip_prefix('\u{feff}').unwrap_or(content);
        if stripped
            .lines()
            .next()
            .is_none_or(|line| line.trim() != "---")
        {
            anyhow::bail!("Skill file must start with YAML frontmatter (---)");
        }

        let (frontmatter, _body) = split_frontmatter(content)
            .ok_or_else(|| anyhow::anyhow!("Missing closing --- in frontmatter"))?;

        let mut manifest = parse_yaml_frontmatter(frontmatter)?;

        validate_identifier("skill name", &manifest.name)?;
        if manifest.description.trim().is_empty() {
            anyhow::bail!("skill description must not be empty");
        }

        let skill_dir = file_path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("SKILL.md has no parent directory"))?;

        // Content path: if not specified, the SKILL.md itself is the content
        if manifest.content_path.as_os_str().is_empty() {
            let file_name = file_path
                .file_name()
                .ok_or_else(|| anyhow::anyhow!("SKILL.md has no file name"))?;
            manifest.content_path =
                resolve_existing_path_within(skill_dir, Path::new(file_name), "content_path")?;
        } else {
            manifest.content_path =
                resolve_existing_path_within(skill_dir, &manifest.content_path, "content_path")?;
        }

        for script in &mut manifest.scripts {
            validate_identifier("script name", &script.name)?;
            if script.description.trim().is_empty() {
                anyhow::bail!("script '{}' description must not be empty", script.name);
            }
            if script.file.trim().is_empty() {
                anyhow::bail!("script '{}' file must not be empty", script.name);
            }
            if script.timeout_secs == 0 || script.timeout_secs > 600 {
                anyhow::bail!(
                    "script '{}' timeout_secs must be between 1 and 600",
                    script.name
                );
            }
            if !script.schema.is_object() {
                anyhow::bail!("script '{}' schema must be a JSON object", script.name);
            }
            let _ =
                resolve_existing_path_within(skill_dir, Path::new(&script.file), "script file")?;
        }

        Ok(manifest)
    }

    /// Compute an auto-trigger specificity score for `user_message`, or `None`
    /// if this skill should not auto-trigger.
    ///
    /// - Skills with `disable_model_invocation: true` never auto-trigger.
    /// - Uses ASCII word-boundary matching to avoid substring false positives.
    /// - Bare skill names only auto-trigger when multi-segment (`-`/`_`) or
    ///   at least 5 characters long, so short names like `ui`/`qa`/`git`/`api`
    ///   never hijack unrelated prompts.
    pub fn trigger_match_score(&self, user_message: &str) -> Option<u32> {
        if self.disable_model_invocation {
            return None;
        }

        let msg_lower = user_message.to_lowercase();
        let mut best: Option<u32> = None;

        // 1. Explicit trigger keywords (highest confidence)
        for trigger in &self.triggers {
            let needle = trigger.to_lowercase();
            if contains_term_with_boundary(&msg_lower, &needle) {
                let score = 100 + needle.trim().len().min(50) as u32;
                best = Some(best.map_or(score, |prev| prev.max(score)));
            }
        }

        // 2. Explicit read_when phrases
        for condition in &self.read_when {
            let needle = condition.to_lowercase();
            if contains_term_with_boundary(&msg_lower, &needle) {
                let score = 80 + needle.trim().len().min(50) as u32;
                best = Some(best.map_or(score, |prev| prev.max(score)));
            }
        }

        // 3. Explicit long / compound skill name mention (skip short generic names)
        let name_eligible =
            self.name.contains('-') || self.name.contains('_') || self.name.len() >= 5;
        if name_eligible {
            let name_lower = self.name.to_lowercase();
            if contains_term_with_boundary(&msg_lower, &name_lower) {
                let score = 60 + name_lower.len().min(50) as u32;
                best = Some(best.map_or(score, |prev| prev.max(score)));
            }
        }

        best
    }

    /// Check if this skill should auto-trigger for the given user message.
    pub fn matches_trigger(&self, user_message: &str) -> bool {
        self.trigger_match_score(user_message).is_some()
    }

    /// Get the content body from a SKILL.md file (everything after the frontmatter).
    pub fn read_body(path: &std::path::Path) -> Result<String> {
        let content = std::fs::read_to_string(path)?;
        if let Some((_, body)) = split_frontmatter(&content) {
            Ok(body.to_string())
        } else {
            Ok(content)
        }
    }

    /// Produce a one-line catalog entry for the agent's system prompt.
    pub fn catalog_line(&self) -> String {
        let mut extras = Vec::new();
        if !self.triggers.is_empty() {
            extras.push(format!("triggers: {}", self.triggers.join(", ")));
        }
        if !self.read_when.is_empty() {
            extras.push(format!("read_when: {}", self.read_when.join("; ")));
        }
        let desc = truncate_single_line(&self.description, 160);
        let extras_str = if extras.is_empty() {
            String::new()
        } else {
            format!(" [{}]", truncate_single_line(&extras.join(" | "), 120))
        };
        format!(
            "- **{}** (p{}): {}{}",
            self.name, self.priority, desc, extras_str
        )
    }
}

fn truncate_single_line(s: &str, max_chars: usize) -> String {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let kept: String = collapsed
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
        format!("{kept}…")
    }
}

fn validate_identifier(label: &str, value: &str) -> Result<()> {
    if value.is_empty()
        || !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        anyhow::bail!("{label} must match [A-Za-z0-9_-]+");
    }
    Ok(())
}

/// Resolve an absolute or skill-relative path and prove that it stays inside
/// the canonical skill directory. This also rejects missing files and symlink
/// escapes before a skill becomes activatable.
pub(crate) fn resolve_existing_path_within(
    skill_dir: &Path,
    requested: &Path,
    label: &str,
) -> Result<PathBuf> {
    let canonical_root = std::fs::canonicalize(skill_dir)
        .with_context(|| format!("failed to resolve skill directory: {}", skill_dir.display()))?;
    let candidate = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        skill_dir.join(requested)
    };
    let canonical = std::fs::canonicalize(&candidate)
        .with_context(|| format!("{label} does not exist: {}", candidate.display()))?;
    if !canonical.starts_with(&canonical_root) {
        anyhow::bail!("{label} escapes skill directory: {}", requested.display());
    }
    if !canonical.is_file() {
        anyhow::bail!("{label} is not a file: {}", candidate.display());
    }
    Ok(canonical)
}

// ── YAML-like frontmatter parser (no serde_yaml dependency) ──────────

fn leading_indent(line: &str) -> usize {
    let mut cols = 0usize;
    for b in line.bytes() {
        match b {
            b' ' => cols += 1,
            b'\t' => cols += 2,
            _ => break,
        }
    }
    cols
}

/// Strip an unquoted trailing `# comment` from a YAML scalar value.
fn strip_inline_comment(val: &str) -> &str {
    let bytes = val.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for (i, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double && b == b'\\' {
            escaped = true;
            continue;
        }
        if !in_double && b == b'\'' {
            in_single = !in_single;
            continue;
        }
        if !in_single && b == b'"' {
            in_double = !in_double;
            continue;
        }
        if !in_single && !in_double && b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return val[..i].trim_end();
        }
    }
    val.trim_end()
}

/// Unquote a YAML scalar value (`"..."`, `'...'`, or bare).
fn unquote_yaml_scalar(raw: &str) -> String {
    let s = strip_inline_comment(raw).trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        return s[1..s.len() - 1].replace("''", "'");
    }
    s.to_string()
}

fn parse_yaml_bool(raw: &str) -> Option<bool> {
    match unquote_yaml_scalar(raw).to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => Some(true),
        "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn is_block_scalar_indicator(val: &str) -> Option<bool> {
    let s = strip_inline_comment(val).trim();
    let first = s.chars().next()?;
    if first != '|' && first != '>' {
        return None;
    }
    let rest = &s[1..];
    if rest
        .chars()
        .all(|c| c == '-' || c == '+' || c.is_ascii_digit())
    {
        Some(first == '>') // true = folded, false = literal
    } else {
        None
    }
}

fn consume_block_scalar(
    lines: &[&str],
    idx: &mut usize,
    parent_indent: usize,
    folded: bool,
) -> String {
    let mut raw_lines: Vec<&str> = Vec::new();
    let mut min_indent: Option<usize> = None;

    while *idx < lines.len() {
        let line = lines[*idx];
        if line.trim().is_empty() {
            raw_lines.push("");
            *idx += 1;
            continue;
        }
        let indent = leading_indent(line);
        if indent <= parent_indent {
            break;
        }
        min_indent = Some(min_indent.map_or(indent, |m| m.min(indent)));
        raw_lines.push(line);
        *idx += 1;
    }

    // Trim trailing empty lines
    while raw_lines.last().is_some_and(|l| l.is_empty()) {
        raw_lines.pop();
    }

    let strip_cols = min_indent.unwrap_or(0);
    let stripped: Vec<&str> = raw_lines
        .into_iter()
        .map(|l| {
            if l.is_empty() {
                ""
            } else {
                let mut byte_idx = 0usize;
                let mut cols = 0usize;
                for (i, ch) in l.char_indices() {
                    if cols >= strip_cols {
                        byte_idx = i;
                        break;
                    }
                    match ch {
                        ' ' => cols += 1,
                        '\t' => cols += 2,
                        _ => {
                            byte_idx = i;
                            break;
                        }
                    }
                    byte_idx = i + ch.len_utf8();
                }
                l[byte_idx..].trim_end()
            }
        })
        .collect();

    if !folded {
        return stripped.join("\n").trim().to_string();
    }

    // YAML folded scalar (`>`): join adjacent non-empty lines with a space,
    // preserve blank lines as paragraph breaks.
    let mut out = String::new();
    let mut prev_blank = false;
    for line in stripped {
        if line.is_empty() {
            if !out.is_empty() {
                prev_blank = true;
            }
            continue;
        }
        if !out.is_empty() {
            if prev_blank {
                out.push('\n');
            } else {
                out.push(' ');
            }
        }
        out.push_str(line.trim());
        prev_blank = false;
    }
    out
}

fn parse_scalar_or_block(
    raw_val: &str,
    lines: &[&str],
    idx: &mut usize,
    parent_indent: usize,
) -> String {
    if let Some(folded) = is_block_scalar_indicator(raw_val) {
        consume_block_scalar(lines, idx, parent_indent, folded)
    } else {
        unquote_yaml_scalar(raw_val)
    }
}

fn parse_yaml_frontmatter(content: &str) -> Result<SkillManifest> {
    let mut name = String::new();
    let mut description = String::new();
    let mut version = "1.0".to_string();
    let mut triggers = Vec::new();
    let mut tags = Vec::new();
    let mut read_when = Vec::new();
    let mut requires = Vec::new();
    let mut provides_tools = Vec::new();
    let mut allowed_tools = Vec::new();
    let mut disable_model_invocation = false;
    let mut user_invocable = true;
    let mut priority: u32 = 0;
    let mut content_path = PathBuf::new();
    let mut scripts: Vec<ScriptEntry> = Vec::new();

    // Track which block/list we're currently parsing
    enum ListMode {
        None,
        Triggers,
        Tags,
        ReadWhen,
        Requires,
        ProvidesTools,
        AllowedTools,
        /// Nested block under an unrecognized top-level key (e.g. `metadata:`).
        IgnoreBlock {
            parent_indent: usize,
        },
        /// Parsing `scripts:` section — accumulating fields for one ScriptEntry.
        Scripts {
            parent_indent: usize,
            current: ScriptEntry,
        },
    }
    let mut list_mode = ListMode::None;

    let lines: Vec<&str> = content.lines().collect();
    let mut idx = 0usize;

    while idx < lines.len() {
        let raw_line = lines[idx];
        idx += 1;

        let indent = leading_indent(raw_line);
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        // Exit ignored nested blocks when indentation drops back to or below parent.
        if let ListMode::IgnoreBlock { parent_indent } = list_mode {
            if indent > parent_indent {
                continue;
            }
            list_mode = ListMode::None;
        }

        // ── Scripts section: nested key-value entries ──────────────────────
        // Exit `ListMode::Scripts` cleanly whenever a non-list key returns to
        // `<= parent_indent` so subsequent top-level fields are NEVER swallowed.
        if let ListMode::Scripts { parent_indent, .. } = list_mode {
            let still_in_scripts = indent > parent_indent || line.starts_with("- ");
            if !still_in_scripts {
                if let ListMode::Scripts { current, .. } =
                    std::mem::replace(&mut list_mode, ListMode::None)
                    && !current.name.is_empty()
                {
                    scripts.push(current);
                }
                // Fall through to parse this top-level key normally!
            } else {
                // Start of a new script entry: flush previous, begin next.
                if let Some(after_dash) = line.strip_prefix("- name:") {
                    let prev_parent = parent_indent;
                    if let ListMode::Scripts { current, .. } =
                        std::mem::replace(&mut list_mode, ListMode::None)
                        && !current.name.is_empty()
                    {
                        scripts.push(current);
                    }
                    let script_name = unquote_yaml_scalar(after_dash);
                    list_mode = ListMode::Scripts {
                        parent_indent: prev_parent,
                        current: ScriptEntry {
                            name: script_name,
                            description: String::new(),
                            file: String::new(),
                            timeout_secs: default_script_timeout(),
                            schema: Value::Object(serde_json::Map::new()),
                        },
                    };
                    continue;
                }

                // Sub-field of the current script entry.
                if let ListMode::Scripts {
                    ref mut current, ..
                } = list_mode
                {
                    if let Some(val) = line.strip_prefix("description:") {
                        current.description = parse_scalar_or_block(val, &lines, &mut idx, indent);
                    } else if let Some(val) = line.strip_prefix("file:") {
                        current.file = unquote_yaml_scalar(val);
                    } else if let Some(val) = line.strip_prefix("timeout_secs:") {
                        current.timeout_secs = unquote_yaml_scalar(val)
                            .parse()
                            .unwrap_or(default_script_timeout());
                    } else if let Some(val) = line.strip_prefix("schema:") {
                        let json_str = unquote_yaml_scalar(val);
                        if let Ok(v) = serde_json::from_str(&json_str) {
                            current.schema = v;
                        } else {
                            // Fallback: wrap as a simple JSON string so validation reports it cleanly.
                            current.schema = Value::String(json_str);
                        }
                    }
                }
                continue;
            }
        }

        // ── Simple list items ──────────────────────────────────────────────
        if let Some(item) = line.strip_prefix("- ") {
            let val = unquote_yaml_scalar(item);
            if !val.is_empty() {
                match list_mode {
                    ListMode::Triggers => triggers.push(val),
                    ListMode::Tags => tags.push(val),
                    ListMode::ReadWhen => read_when.push(val),
                    ListMode::Requires => requires.push(val),
                    ListMode::ProvidesTools => provides_tools.push(val),
                    ListMode::AllowedTools => allowed_tools.push(val),
                    ListMode::None | ListMode::IgnoreBlock { .. } => {}
                    ListMode::Scripts { .. } => unreachable!(),
                }
            }
            continue;
        }

        // Ignore unexpected indented lines outside active list/block modes.
        if indent > 0 {
            continue;
        }

        // ── Top-level list fields ──────────────────────────────────────────
        if let Some(inline) = line.strip_prefix("scripts:") {
            let trimmed = strip_inline_comment(inline).trim();
            if trimmed == "[]" {
                list_mode = ListMode::None;
                continue;
            }
            list_mode = ListMode::Scripts {
                parent_indent: indent,
                current: ScriptEntry {
                    name: String::new(),
                    description: String::new(),
                    file: String::new(),
                    timeout_secs: default_script_timeout(),
                    schema: Value::Object(serde_json::Map::new()),
                },
            };
            continue;
        }

        if let Some(inline) = line.strip_prefix("triggers:") {
            list_mode = ListMode::Triggers;
            if let Some(arr) = parse_inline_list(strip_inline_comment(inline).trim()) {
                triggers = arr;
                list_mode = ListMode::None;
            }
            continue;
        }
        if let Some(inline) = line.strip_prefix("tags:") {
            list_mode = ListMode::Tags;
            if let Some(arr) = parse_inline_list(strip_inline_comment(inline).trim()) {
                tags = arr;
                list_mode = ListMode::None;
            }
            continue;
        }
        if let Some(inline) = line.strip_prefix("read_when:") {
            list_mode = ListMode::ReadWhen;
            if let Some(arr) = parse_inline_list(strip_inline_comment(inline).trim()) {
                read_when = arr;
                list_mode = ListMode::None;
            }
            continue;
        }
        if let Some(inline) = line.strip_prefix("requires:") {
            list_mode = ListMode::Requires;
            if let Some(arr) = parse_inline_list(strip_inline_comment(inline).trim()) {
                requires = arr;
                list_mode = ListMode::None;
            }
            continue;
        }
        if let Some(inline) = line.strip_prefix("provides_tools:") {
            list_mode = ListMode::ProvidesTools;
            if let Some(arr) = parse_inline_list(strip_inline_comment(inline).trim()) {
                provides_tools = arr;
                list_mode = ListMode::None;
            }
            continue;
        }
        if let Some(inline) = line
            .strip_prefix("allowed_tools:")
            .or_else(|| line.strip_prefix("allowed-tools:"))
        {
            let trimmed = strip_inline_comment(inline).trim();
            if let Some(arr) = parse_inline_list(trimmed) {
                allowed_tools = arr;
                list_mode = ListMode::None;
            } else if !trimmed.is_empty() {
                // Support comma- or whitespace-separated spec form (`allowed-tools: Read, Grep`)
                allowed_tools = unquote_yaml_scalar(trimmed)
                    .split([',', ' '])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect();
                list_mode = ListMode::None;
            } else {
                list_mode = ListMode::AllowedTools;
            }
            continue;
        }

        // ── Top-level scalar fields ────────────────────────────────────────
        list_mode = ListMode::None;
        if let Some(val) = line.strip_prefix("name:") {
            name = unquote_yaml_scalar(val);
        } else if let Some(val) = line.strip_prefix("description:") {
            description = parse_scalar_or_block(val, &lines, &mut idx, indent);
        } else if let Some(val) = line.strip_prefix("version:") {
            version = unquote_yaml_scalar(val);
        } else if let Some(val) = line.strip_prefix("priority:") {
            priority = unquote_yaml_scalar(val).parse().unwrap_or(0);
        } else if let Some(val) = line
            .strip_prefix("disable_model_invocation:")
            .or_else(|| line.strip_prefix("disable-model-invocation:"))
        {
            if let Some(b) = parse_yaml_bool(val) {
                disable_model_invocation = b;
            }
        } else if let Some(val) = line
            .strip_prefix("user_invocable:")
            .or_else(|| line.strip_prefix("user-invocable:"))
        {
            if let Some(b) = parse_yaml_bool(val) {
                user_invocable = b;
            }
        } else if let Some(val) = line.strip_prefix("content_path:") {
            content_path = PathBuf::from(unquote_yaml_scalar(val));
        } else if let Some(val) = line.strip_prefix("content:") {
            content_path = PathBuf::from(unquote_yaml_scalar(val));
        } else if let Some((_, rhs)) = line.split_once(':') {
            // Unrecognized top-level key: skip nested block scalar or mapping so
            // keys inside e.g. `metadata:` never overwrite top-level fields.
            let rhs_clean = strip_inline_comment(rhs).trim();
            if let Some(folded) = is_block_scalar_indicator(rhs_clean) {
                let _ = consume_block_scalar(&lines, &mut idx, indent, folded);
            } else if rhs_clean.is_empty() {
                list_mode = ListMode::IgnoreBlock {
                    parent_indent: indent,
                };
            }
        }
    }

    // Flush final script entry if one was being accumulated.
    if let ListMode::Scripts { current, .. } = list_mode
        && !current.name.is_empty()
    {
        scripts.push(current);
    }

    Ok(SkillManifest {
        name,
        description,
        version,
        triggers,
        tags,
        read_when,
        requires,
        provides_tools,
        allowed_tools,
        disable_model_invocation,
        user_invocable,
        priority,
        content_path,
        scripts,
    })
}

/// Parse inline list like `[a, b, c]` or `[a,b,c]`.
fn parse_inline_list(s: &str) -> Option<Vec<String>> {
    let s = s.trim();
    if s.starts_with('[') && s.ends_with(']') {
        let inner = &s[1..s.len() - 1];
        let mut items = Vec::new();
        let mut current = String::new();
        let mut in_single = false;
        let mut in_double = false;
        let mut escaped = false;
        for ch in inner.chars() {
            if escaped {
                current.push(ch);
                escaped = false;
                continue;
            }
            if in_double && ch == '\\' {
                current.push(ch);
                escaped = true;
                continue;
            }
            if !in_double && ch == '\'' {
                in_single = !in_single;
                current.push(ch);
                continue;
            }
            if !in_single && ch == '"' {
                in_double = !in_double;
                current.push(ch);
                continue;
            }
            if !in_single && !in_double && ch == ',' {
                let val = unquote_yaml_scalar(&current);
                if !val.is_empty() {
                    items.push(val);
                }
                current.clear();
            } else {
                current.push(ch);
            }
        }
        let val = unquote_yaml_scalar(&current);
        if !val.is_empty() {
            items.push(val);
        }
        Some(items)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_parse_markdown_frontmatter() {
        let content = r#"---
name: rust-patterns
description: Idiomatic Rust patterns
version: "2.0"
triggers:
  - rust
  - ownership
  - borrow
tags:
  - rust
  - patterns
read_when:
  - Editing Rust source files
requires: []
provides_tools: []
priority: 10
---
This is the skill content"#;

        let dir = PathBuf::from("/tmp/test_skill_parse2");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), content).unwrap();

        let manifest = SkillManifest::from_file(&dir.join("SKILL.md")).unwrap();
        assert_eq!(manifest.name, "rust-patterns");
        assert_eq!(manifest.version, "2.0");
        assert_eq!(manifest.priority, 10);
        assert_eq!(manifest.triggers.len(), 3);
        assert_eq!(manifest.read_when.len(), 1);
        assert!(manifest.triggers.contains(&"rust".to_string()));
        assert!(
            manifest
                .read_when
                .contains(&"Editing Rust source files".to_string())
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_inline_list_parsing() {
        let content = r#"---
name: inline-test
description: Test inline arrays
triggers: [rust, refactor, "multi word"]
tags: [lang, tool]
priority: 5
---
content"#;

        let dir = PathBuf::from("/tmp/test_skill_inline");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), content).unwrap();

        let manifest = SkillManifest::from_file(&dir.join("SKILL.md")).unwrap();
        assert_eq!(manifest.triggers.len(), 3);
        assert!(manifest.triggers.contains(&"multi word".to_string()));
        assert_eq!(manifest.tags.len(), 2);
        assert_eq!(manifest.priority, 5);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_trigger_matching() {
        let manifest = SkillManifest {
            name: "git-workflow".to_string(),
            description: "Git workflow patterns".to_string(),
            triggers: vec![
                "git".to_string(),
                "commit".to_string(),
                "branch".to_string(),
            ],
            read_when: vec!["working with git".to_string()],
            ..Default::default()
        };

        assert!(manifest.matches_trigger("帮我创建一个 git branch"));
        assert!(manifest.matches_trigger("how to git commit properly"));
        assert!(manifest.matches_trigger("working with git today"));
        assert!(!manifest.matches_trigger("how to write Python code"));
        // Word-boundary protection: "digital" must NOT match trigger "git"
        assert!(!manifest.matches_trigger("build a digital clock"));
        // Later valid occurrence still matches after an invalid substring
        assert!(manifest.matches_trigger("digital assets in git repo"));

        let line = manifest.catalog_line();
        assert!(line.contains("git-workflow"));
        assert!(line.contains("triggers:"));
        assert!(line.contains("read_when:"));
        assert!(line.contains("working with git"));
    }

    #[test]
    fn test_trigger_matches_name() {
        let manifest = SkillManifest {
            name: "docker-deploy".to_string(),
            description: "Docker deployment".to_string(),
            ..Default::default()
        };

        // Compound name match still works even without explicit triggers
        assert!(manifest.matches_trigger("use docker-deploy skill"));
        assert!(!manifest.matches_trigger("write some code"));

        // Short generic names without triggers must NOT auto-trigger
        let short_skill = SkillManifest {
            name: "ui".to_string(),
            description: "UI design".to_string(),
            ..Default::default()
        };
        assert!(!short_skill.matches_trigger("build a guide that requires ui tweaks"));

        // disable_model_invocation suppresses all auto-triggering
        let manual_only = SkillManifest {
            name: "prod-deploy".to_string(),
            description: "Production deploy".to_string(),
            triggers: vec!["deploy".to_string()],
            disable_model_invocation: true,
            ..Default::default()
        };
        assert!(!manual_only.matches_trigger("please deploy prod-deploy now"));
    }

    #[test]
    fn test_parse_scripts_section() {
        let content = r#"---
name: deploy-skill
description: A skill with scripts
scripts:
  - name: deploy
    description: "Deploy the app"
    file: scripts/deploy.sh
    timeout_secs: 120
    schema: '{"type": "object", "properties": {"env": {"type": "string", "enum": ["staging", "production"]}, "dry_run": {"type": "boolean"}}, "required": ["env"]}'
  - name: health_check
    description: "Run health check"
    file: scripts/check.py
    timeout_secs: 30
    schema: '{"type": "object", "properties": {}}'
---
Some content"#;

        let dir = PathBuf::from("/tmp/test_skill_scripts");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("scripts")).unwrap();
        fs::write(dir.join("scripts/deploy.sh"), "#!/bin/sh\n").unwrap();
        fs::write(dir.join("scripts/check.py"), "print('ok')\n").unwrap();
        fs::write(dir.join("SKILL.md"), content).unwrap();

        let manifest = SkillManifest::from_file(&dir.join("SKILL.md")).unwrap();
        assert_eq!(manifest.name, "deploy-skill");
        assert_eq!(manifest.scripts.len(), 2);

        let deploy = &manifest.scripts[0];
        assert_eq!(deploy.name, "deploy");
        assert_eq!(deploy.description, "Deploy the app");
        assert_eq!(deploy.file, "scripts/deploy.sh");
        assert_eq!(deploy.timeout_secs, 120);
        assert!(deploy.schema.get("properties").is_some());

        let hc = &manifest.scripts[1];
        assert_eq!(hc.name, "health_check");
        assert_eq!(hc.timeout_secs, 30);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_scripts_empty_list() {
        let content = r#"---
name: no-scripts
description: No scripts
scripts: []
---
content"#;

        let dir = PathBuf::from("/tmp/test_skill_no_scripts");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), content).unwrap();

        let manifest = SkillManifest::from_file(&dir.join("SKILL.md")).unwrap();
        assert!(manifest.scripts.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn relative_content_path_is_resolved_from_skill_directory() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("references")).unwrap();
        fs::write(dir.path().join("references/main.md"), "Reference body").unwrap();
        fs::write(
            dir.path().join("SKILL.md"),
            "---\nname: external-content\ndescription: d\ncontent_path: references/main.md\n---\nIgnored\n",
        )
        .unwrap();
        let manifest = SkillManifest::from_file(&dir.path().join("SKILL.md")).unwrap();
        assert!(manifest.content_path.is_absolute());
        assert_eq!(
            SkillManifest::read_body(&manifest.content_path).unwrap(),
            "Reference body"
        );
    }

    #[test]
    fn content_and_script_paths_cannot_escape_skill_directory() {
        let root = tempfile::tempdir().unwrap();
        let skill = root.path().join("skill");
        fs::create_dir_all(&skill).unwrap();
        fs::write(root.path().join("outside.md"), "outside").unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: escape\ndescription: d\ncontent_path: ../outside.md\n---\nBody\n",
        )
        .unwrap();
        let error = SkillManifest::from_file(&skill.join("SKILL.md")).unwrap_err();
        assert!(error.to_string().contains("escapes skill directory"));
    }

    #[test]
    fn parser_exits_scripts_section_and_supports_multiline_and_spec_fields() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("scripts")).unwrap();
        fs::write(dir.path().join("scripts/run.sh"), "#!/bin/sh\necho ok\n").unwrap();
        let content = r#"---
# leading comment
name: 'spec-skill'
scripts:
  - name: run
    description: 'Run check'
    file: scripts/run.sh
    timeout_secs: 45 # inline comment
description: >
  Multi-line folded description
  covering --- dashes safely.
metadata:
  version: "9.9.9"
  author: someone
version: '3.1'
priority: 42 # high priority
disable-model-invocation: true
user-invocable: false
allowed-tools: [read_file, grep]
tags: [spec, yaml]
---
Body text here
"#;
        fs::write(dir.path().join("SKILL.md"), content).unwrap();
        let m = SkillManifest::from_file(&dir.path().join("SKILL.md")).unwrap();
        assert_eq!(m.name, "spec-skill");
        assert_eq!(
            m.description,
            "Multi-line folded description covering --- dashes safely."
        );
        assert_eq!(
            m.version, "3.1",
            "nested metadata.version must not clobber top-level version"
        );
        assert_eq!(m.priority, 42);
        assert!(m.disable_model_invocation);
        assert!(!m.user_invocable);
        assert_eq!(m.allowed_tools, vec!["read_file", "grep"]);
        assert_eq!(m.tags, vec!["spec", "yaml"]);
        assert_eq!(m.scripts.len(), 1);
        assert_eq!(m.scripts[0].name, "run");
        assert_eq!(m.scripts[0].description, "Run check");
        assert_eq!(m.scripts[0].timeout_secs, 45);
        assert_eq!(
            SkillManifest::read_body(&dir.path().join("SKILL.md")).unwrap(),
            "Body text here"
        );
    }
}
