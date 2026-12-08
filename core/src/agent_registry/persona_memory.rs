//! Curated per-agent Markdown persona memory (`~/.agverse/agents/<agent_id>/memory.md`).
//!
//! Replaces noisy raw chat-pair dumps into `agent_memory` with a clean,
//! inspectable, editable Markdown notebook per custom agent — paired with a
//! read-only excerpt of the user's shared global `~/.agverse/agverse.md` so
//! every agent automatically respects global preferences without duplicating them.

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use crate::client::OpenAIClient;
use crate::memory::agverse_md::{InjectOptions, prepare_for_injection};
use crate::memory::storage::Storage;
use crate::tools::{Tool, ToolRegistry};
use crate::types::Message;

use super::AgentDef;

/// Maximum characters of an agent's own `memory.md` injected into its system prompt.
pub const AGENT_MEMORY_BUDGET_CHARS: usize = 3_000;
/// Maximum characters of shared global `~/.agverse/agverse.md` injected read-only into agents.
pub const SHARED_GLOBAL_PROFILE_BUDGET_CHARS: usize = 1_500;
/// Soft character limit for on-disk agent `memory.md` before `save_agent_note` advises pruning.
pub const AGENT_MEMORY_SOFT_LIMIT_CHARS: usize = 4_500;
/// Maximum characters for a single saved note bullet.
pub const AGENT_NOTE_MAX_CHARS: usize = 240;

/// Canonical lazy sections for an agent's personal notebook (only created when non-empty).
pub const AGENT_MEMORY_SECTIONS: &[&str] = &[
    "Role Standards & Rules",
    "Domain Notes & Findings",
    "Lessons & Pitfalls",
    "Working Style",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentPersonaMemoryView {
    pub agent_id: String,
    pub path: String,
    pub content: String,
    pub char_count: usize,
    pub budget_chars: usize,
    pub has_backup: bool,
    pub global_profile_preview: String,
    pub global_profile_chars: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentNoteOutcome {
    Added { section: String, bullet: String },
    Duplicate { section: String },
    Removed { count: usize },
}

/// Normalize a section label (English or Chinese) to one of the 4 canonical notebook sections.
pub fn normalize_agent_section(raw: &str) -> &'static str {
    let key = raw.trim().trim_start_matches('#').trim().to_lowercase();
    if key.contains("lesson")
        || key.contains("pitfall")
        || key.contains("mistake")
        || key.contains("踩坑")
        || key.contains("教训")
    {
        return "Lessons & Pitfalls";
    }
    if key.contains("style")
        || key.contains("format")
        || key.contains("preference")
        || key.contains("风格")
        || key.contains("偏好")
        || key.contains("习惯")
    {
        return "Working Style";
    }
    if key.contains("domain")
        || key.contains("finding")
        || key.contains("knowledge")
        || key.contains("领域")
        || key.contains("结论")
        || key.contains("笔记")
    {
        return "Domain Notes & Findings";
    }
    "Role Standards & Rules"
}

pub fn backup_path_for(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("memory.md");
    path.with_file_name(format!("{file_name}.prev.bak"))
}

pub fn read_agent_memory_at(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(err).with_context(|| format!("failed to read {}", path.display())),
    }
}

/// Atomically write an agent's `memory.md`, saving any previous non-empty content to `.prev.bak`.
pub fn write_agent_memory_at(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    if let Ok(prev) = std::fs::read_to_string(path)
        && !prev.trim().is_empty()
        && prev != content
    {
        let _ = std::fs::write(backup_path_for(path), prev);
    }
    let trimmed = content.trim();
    let normalized = if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}\n")
    };
    let tmp = path.with_extension("md.tmp");
    std::fs::write(&tmp, &normalized)
        .with_context(|| format!("failed to write temp file {}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .with_context(|| format!("failed to replace {}", path.display()))?;
    Ok(())
}

pub fn restore_agent_memory_backup_at(path: &Path) -> Result<String> {
    let bak = backup_path_for(path);
    let content = std::fs::read_to_string(&bak)
        .with_context(|| format!("no backup found at {}", bak.display()))?;
    write_agent_memory_at(path, &content)?;
    Ok(content)
}

/// Reject prompt/chatter garbage from being saved as a durable persona note.
fn sanitize_note(raw: &str) -> Result<String> {
    let compact: String = raw
        .replace('\r', "\n")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let cleaned = compact
        .trim()
        .trim_start_matches(['-', '*', '•'])
        .trim()
        .to_string();
    if cleaned.chars().count() < 4 {
        bail!("note is too short; save only durable standards, domain facts, or lessons.");
    }
    if cleaned.contains("<channel_turn_context>")
        || cleaned.contains("<agent_persona_memory>")
        || cleaned.contains("<shared_user_profile>")
        || cleaned.contains("Budgets remaining:")
    {
        bail!("refusing to save internal system/channel context into persona memory.");
    }
    if cleaned.chars().count() > AGENT_NOTE_MAX_CHARS {
        let clipped: String = cleaned.chars().take(AGENT_NOTE_MAX_CHARS - 1).collect();
        return Ok(format!("{clipped}…"));
    }
    Ok(cleaned)
}

fn normalize_for_dedup(line: &str) -> String {
    line.trim()
        .trim_start_matches(['-', '*', '•'])
        .trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Append a concise bullet under a canonical section of `memory.md` (creating the section lazily).
pub fn append_agent_note_at(
    path: &Path,
    raw_section: &str,
    raw_note: &str,
) -> Result<AgentNoteOutcome> {
    let section = normalize_agent_section(raw_section);
    let note = sanitize_note(raw_note)?;
    let existing = read_agent_memory_at(path)?;

    let needle = normalize_for_dedup(&note);
    for line in existing.lines() {
        let trimmed = line.trim();
        if (trimmed.starts_with("- ") || trimmed.starts_with("* "))
            && normalize_for_dedup(trimmed) == needle
        {
            return Ok(AgentNoteOutcome::Duplicate {
                section: section.to_string(),
            });
        }
    }

    if existing.chars().count() + note.chars().count() > AGENT_MEMORY_SOFT_LIMIT_CHARS {
        bail!(
            "agent memory.md is at capacity ({} chars, limit {}). Remove an obsolete note first with action='remove'.",
            existing.chars().count(),
            AGENT_MEMORY_SOFT_LIMIT_CHARS
        );
    }

    let bullet = format!("- {note}");
    let header = format!("## {section}");
    let updated = insert_bullet_under_section(&existing, &header, &bullet);
    write_agent_memory_at(path, &updated)?;
    Ok(AgentNoteOutcome::Added {
        section: section.to_string(),
        bullet,
    })
}

/// Remove bullets matching `query` (case-insensitive substring) from `memory.md`,
/// pruning any sections that become empty.
pub fn remove_agent_note_at(path: &Path, query: &str) -> Result<AgentNoteOutcome> {
    let needle = query.trim().to_lowercase();
    if needle.chars().count() < 2 {
        bail!("query must be at least 2 characters.");
    }
    let existing = read_agent_memory_at(path)?;
    if existing.trim().is_empty() {
        return Ok(AgentNoteOutcome::Removed { count: 0 });
    }
    let mut removed = 0usize;
    let mut kept_lines: Vec<&str> = Vec::new();
    for line in existing.lines() {
        let trimmed = line.trim();
        if (trimmed.starts_with("- ") || trimmed.starts_with("* "))
            && trimmed.to_lowercase().contains(&needle)
        {
            removed += 1;
            continue;
        }
        kept_lines.push(line);
    }
    if removed == 0 {
        return Ok(AgentNoteOutcome::Removed { count: 0 });
    }
    let cleaned = prune_empty_sections(&kept_lines.join("\n"));
    write_agent_memory_at(path, &cleaned)?;
    Ok(AgentNoteOutcome::Removed { count: removed })
}

fn insert_bullet_under_section(doc: &str, header: &str, bullet: &str) -> String {
    if doc.trim().is_empty() {
        return format!("{header}\n{bullet}\n");
    }
    let lines: Vec<&str> = doc.lines().collect();
    if let Some(start) = lines.iter().position(|line| line.trim().eq_ignore_ascii_case(header)) {
        let mut insert_at = lines.len();
        for (idx, line) in lines.iter().enumerate().skip(start + 1) {
            if line.trim_start().starts_with("## ") {
                insert_at = idx;
                break;
            }
        }
        // Step back past trailing blank lines before the next header.
        while insert_at > start + 1 && lines[insert_at - 1].trim().is_empty() {
            insert_at -= 1;
        }
        let mut out: Vec<String> = lines[..insert_at].iter().map(|s| (*s).to_string()).collect();
        out.push(bullet.to_string());
        if insert_at < lines.len() {
            if !lines[insert_at].trim().is_empty() {
                out.push(String::new());
            }
            out.extend(lines[insert_at..].iter().map(|s| (*s).to_string()));
        }
        return format!("{}\n", out.join("\n").trim_end());
    }
    format!("{}\n\n{header}\n{bullet}\n", doc.trim_end())
}

fn prune_empty_sections(doc: &str) -> String {
    let lines: Vec<&str> = doc.lines().collect();
    let mut blocks: Vec<String> = Vec::new();
    let mut preamble: Vec<&str> = Vec::new();
    let mut current_header: Option<&str> = None;
    let mut current_body: Vec<&str> = Vec::new();

    let flush = |header: Option<&str>, body: &[&str], out: &mut Vec<String>| {
        if let Some(h) = header {
            let trimmed: Vec<&str> = body
                .iter()
                .copied()
                .filter(|l| !l.trim().is_empty())
                .collect();
            if !trimmed.is_empty() {
                out.push(format!("{h}\n{}", trimmed.join("\n")));
            }
        }
    };

    for line in lines {
        if line.trim_start().starts_with("## ") {
            flush(current_header, &current_body, &mut blocks);
            current_header = Some(line.trim());
            current_body.clear();
        } else if current_header.is_none() {
            if !line.trim().is_empty() {
                preamble.push(line);
            }
        } else {
            current_body.push(line);
        }
    }
    flush(current_header, &current_body, &mut blocks);

    let mut parts = Vec::new();
    if !preamble.is_empty() {
        parts.push(preamble.join("\n"));
    }
    parts.extend(blocks);
    parts.join("\n\n")
}

/// Build the clean, single-source prompt section combining:
/// 1) Read-only excerpt of shared global `~/.agverse/agverse.md` (user language, identity, prefs)
/// 2) This agent's own curated `~/.agverse/agents/<id>/memory.md` notebook (when `memory_enabled`)
pub fn format_agent_memory_prompt(
    global_agverse_md: Option<&str>,
    agent_memory_md: Option<&str>,
    memory_enabled: bool,
) -> String {
    let mut blocks = Vec::new();

    if let Some(global_raw) = global_agverse_md {
        let prepared = prepare_for_injection(
            global_raw,
            &InjectOptions {
                budget_chars: SHARED_GLOBAL_PROFILE_BUDGET_CHARS,
                pending_inject_max: 0,
            },
        );
        if !prepared.trim().is_empty() {
            blocks.push(format!(
                "<shared_user_profile>\n\
                 Shared global user preferences (read-only; applies across all agents):\n\
                 {prepared}\n\
                 </shared_user_profile>"
            ));
        }
    }

    if memory_enabled {
        let own = agent_memory_md
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| clip_to_budget(raw, AGENT_MEMORY_BUDGET_CHARS));
        if let Some(notes) = own {
            blocks.push(format!(
                "<agent_persona_memory>\n\
                 Your persistent persona notebook (use `save_agent_note` to add durable role standards, domain findings, or lessons — never raw chat chatter):\n\
                 {notes}\n\
                 </agent_persona_memory>"
            ));
        } else {
            blocks.push(
                "<agent_persona_memory>\n\
                 Your persistent persona notebook is currently empty. When the user gives you durable role standards, criteria, or you uncover a reusable lesson, call `save_agent_note` to remember it across future sessions.\n\
                 </agent_persona_memory>"
                    .to_string(),
            );
        }
    }

    blocks.join("\n\n")
}

fn clip_to_budget(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out = String::new();
    for line in text.lines() {
        let added = line.chars().count() + usize::from(!out.is_empty());
        if out.chars().count() + added > max_chars.saturating_sub(24) {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
    }
    if out.is_empty() {
        let clipped: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        return format!("{clipped}…");
    }
    out.push_str("\n… (truncated)");
    out
}

/// Use an LLM to deduplicate and reorganize an agent's `memory.md` into the 4 canonical sections.
/// Always backs up the previous content to `memory.md.prev.bak` first.
pub async fn reorganize_agent_memory_at(
    path: &Path,
    agent_name: &str,
    client: &OpenAIClient,
) -> Result<(String, usize, usize)> {
    let original = read_agent_memory_at(path)?;
    if original.trim().is_empty() {
        bail!("agent memory.md is empty — nothing to reorganize.");
    }
    let before_chars = original.chars().count();
    let system = format!(
        "You are curating the persistent persona notebook (`memory.md`) for custom agent \"{agent_name}\" (3,000-character budget).\n\
         Rewrite it into clean, deduplicated, high-signal Markdown using ONLY the non-empty sections from:\n\
         - `## Role Standards & Rules`\n\
         - `## Domain Notes & Findings`\n\
         - `## Lessons & Pitfalls`\n\
         - `## Working Style`\n\n\
         Rules:\n\
         - Keep every genuinely durable standard, metric, domain finding, and lesson.\n\
         - Merge duplicates, resolve contradictions (keep the newest/clearest rule), and drop greetings, one-off chatter, or system tags.\n\
         - Omit empty sections completely.\n\
         - Match the user's primary language (keep concise bullets, <= 1 line each).\n\
         - Stay comfortably under 3,000 characters.\n\
         - Output ONLY raw Markdown (no surrounding code fences or commentary)."
    );
    let messages = vec![
        Message::system(&system),
        Message::user(&format!("Current memory.md to reorganize:\n\n{original}")),
    ];
    let (raw, _) = client
        .chat_completion(&messages, &[])
        .await
        .context("LLM failed while reorganizing agent memory.md")?;
    let cleaned = strip_markdown_fence(raw.trim());
    if cleaned.trim().is_empty() {
        bail!("LLM returned empty reorganized memory.md");
    }
    write_agent_memory_at(path, &cleaned)?;
    let after_chars = cleaned.chars().count();
    Ok((cleaned, before_chars, after_chars))
}

fn strip_markdown_fence(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    if s.starts_with("```") {
        if let Some(idx) = s.find('\n') {
            s = s[idx + 1..].to_string();
        }
        if let Some(stripped) = s.trim_end().strip_suffix("```") {
            s = stripped.trim().to_string();
        }
    }
    s
}

/// Summary of a multi-agent channel that this agent belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentChannelMembershipSummary {
    pub title: String,
    pub role: String,
}

/// List multi-agent channels (members > 1) that `agent_id` belongs to.
pub fn list_agent_channels(storage: &Storage, agent_id: &str) -> Vec<AgentChannelMembershipSummary> {
    let db = storage.read_conn();
    let Ok(mut stmt) = db.prepare(
        "SELECT COALESCE(NULLIF(TRIM(ac.title), ''), ac.id) AS title, cm.role
         FROM channel_memberships AS cm
         JOIN agent_conversations AS ac ON ac.id = cm.channel_id
         WHERE cm.agent_id = ?1
           AND (SELECT COUNT(*) FROM channel_memberships WHERE channel_id = ac.id) > 1
         ORDER BY ac.updated_at DESC
         LIMIT 12",
    ) else {
        return Vec::new();
    };
    stmt.query_map(rusqlite::params![agent_id], |row| {
        Ok(AgentChannelMembershipSummary {
            title: row.get(0)?,
            role: row.get(1)?,
        })
    })
    .ok()
    .map(|rows| rows.filter_map(Result::ok).collect())
    .unwrap_or_default()
}

/// Build the default self-awareness identity card injected into every custom agent
/// so it always knows its own name, description, bound skills, channels, and self-tools.
pub fn format_agent_identity_block(
    agent: &AgentDef,
    effective_skills: &[String],
    channels: &[AgentChannelMembershipSummary],
    has_memory_tool: bool,
) -> String {
    let mut lines = vec![format!("Name: {} (id: {})", agent.name.trim(), agent.id.trim())];
    let desc = agent.description.trim();
    if !desc.is_empty() && !desc.eq_ignore_ascii_case(agent.name.trim()) {
        lines.push(format!("Description: {desc}"));
    }
    if effective_skills.is_empty() {
        lines.push("Bound skills: (none)".to_string());
    } else {
        lines.push(format!("Bound skills: {}", effective_skills.join(", ")));
    }
    if !channels.is_empty() {
        let formatted: Vec<String> = channels
            .iter()
            .map(|c| {
                let role = if c.role.eq_ignore_ascii_case("lead") {
                    "Lead"
                } else {
                    "Member"
                };
                format!("#{} ({role})", c.title)
            })
            .collect();
        lines.push(format!("Team channels you belong to: {}", formatted.join(", ")));
    }
    lines.push("Built-in self-awareness tools:".to_string());
    lines.push(
        "- `get_my_history(limit?, query?)`: inspect your own recent runs, replies, and tasks across direct chats, channels, workflows, and cronjobs. Call this whenever the user asks what you did recently or references earlier work from another room."
            .to_string(),
    );
    if has_memory_tool {
        lines.push(
            "- `save_agent_note(action, section, note)`: save or remove durable role standards, domain findings, or lessons in your personal `memory.md` notebook."
                .to_string(),
        );
    }
    format!("<agent_identity>\n{}\n</agent_identity>", lines.join("\n"))
}

/// Register the read-only `get_my_history` tool scoped strictly to this agent's own activity.
pub fn register_agent_history_tool(
    registry: &mut ToolRegistry,
    storage: Storage,
    agent_id: String,
    agent_name: String,
) {
    registry.register(Box::new(AgentHistoryLookupTool {
        storage,
        agent_id,
        agent_name,
    }));
}

struct AgentHistoryLookupTool {
    storage: Storage,
    agent_id: String,
    agent_name: String,
}

#[async_trait]
impl Tool for AgentHistoryLookupTool {
    fn name(&self) -> &str {
        "get_my_history"
    }

    fn description(&self) -> &str {
        "Read YOUR own recent activity history across direct chats, team channels, workflows, and cronjobs. \
         Use this when the user asks what you worked on recently or refers to past tasks you did in other rooms."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "limit": {
                    "type": "integer",
                    "description": "How many recent runs to return (default 12, max 30)."
                },
                "query": {
                    "type": "string",
                    "description": "Optional case-insensitive keyword filter across input, output, or channel name."
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|n| (n as usize).clamp(1, 30))
            .unwrap_or(12);
        let query = args
            .get("query")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty());
        let storage = self.storage.clone();
        let agent_id = self.agent_id.clone();
        let agent_name = self.agent_name.clone();

        tokio::task::spawn_blocking(move || {
            query_agent_activity_digest(&storage, &agent_id, &agent_name, limit, query.as_deref())
        })
        .await?
    }
}

pub fn query_agent_activity_digest(
    storage: &Storage,
    agent_id: &str,
    agent_name: &str,
    limit: usize,
    query: Option<&str>,
) -> Result<String> {
    let db = storage.read_conn();
    // Fetch a wider slice when filtering by query so we still return up to `limit` matches.
    let fetch = if query.is_some() { 100i64 } else { limit as i64 };
    let mut stmt = db.prepare(
        "SELECT h.trigger, h.input, h.output, h.success, h.created_at,
                COALESCE(ac.title, '') AS channel_title,
                COALESCE((SELECT COUNT(*) FROM channel_memberships cm WHERE cm.channel_id = ac.id), 0) AS member_count
         FROM agent_history AS h
         LEFT JOIN agent_conversations AS ac ON ac.session_id = h.session_id
         WHERE h.agent_id = ?1
         ORDER BY h.created_at DESC
         LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(rusqlite::params![agent_id, fetch], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)? != 0,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })?
        .filter_map(Result::ok);

    let mut lines = Vec::new();
    for (trigger, input, output, success, created_at, channel_title, member_count) in rows {
        let context_label = if member_count > 1 {
            let label = channel_title.trim();
            if label.is_empty() {
                "Team Channel".to_string()
            } else {
                format!("Channel \"#{label}\"")
            }
        } else if trigger == "channel_turn" || member_count == 1 {
            "Direct Chat".to_string()
        } else if trigger.is_empty() {
            "Run".to_string()
        } else {
            trigger.clone()
        };

        let clean_in = summarize_history_snippet(&input, 160);
        let clean_out = summarize_history_snippet(&output, 220);

        if let Some(q) = query {
            let haystack = format!(
                "{} {} {} {}",
                context_label.to_lowercase(),
                trigger.to_lowercase(),
                clean_in.to_lowercase(),
                clean_out.to_lowercase()
            );
            if !haystack.contains(q) {
                continue;
            }
        }

        let status = if success { "ok" } else { "failed" };
        let ts = created_at.get(..19).unwrap_or(&created_at).replace('T', " ");
        lines.push(format!(
            "- [{ts}] ({context_label}, {status}) Request: \"{clean_in}\" → Reply: \"{clean_out}\""
        ));
        if lines.len() >= limit {
            break;
        }
    }

    if lines.is_empty() {
        return Ok(match query {
            Some(q) => format!(
                "No past activity records found for {agent_name} matching \"{q}\"."
            ),
            None => format!("No prior execution history recorded yet for {agent_name}."),
        });
    }
    Ok(format!(
        "Recent activity history for {agent_name} ({} shown, newest first):\n{}",
        lines.len(),
        lines.join("\n")
    ))
}

fn summarize_history_snippet(raw: &str, max_chars: usize) -> String {
    // Strip <think>...</think> blocks if any leaked into stored outputs.
    let mut text = raw.to_string();
    while let Some(start) = text.find("<think>") {
        if let Some(end_rel) = text[start..].find("</think>") {
            text.replace_range(start..start + end_rel + "</think>".len(), " ");
        } else {
            text.truncate(start);
            break;
        }
    }
    let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= max_chars {
        compact
    } else {
        let clipped: String = compact.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{clipped}…")
    }
}

/// Register the `save_agent_note` tool scoped strictly to this agent's `memory.md`.
pub fn register_agent_memory_tool(
    registry: &mut ToolRegistry,
    agent_id: String,
    agent_name: String,
    memory_path: PathBuf,
) {
    registry.register(Box::new(AgentMemoryNoteTool {
        agent_id,
        agent_name,
        memory_path,
    }));
}

struct AgentMemoryNoteTool {
    agent_id: String,
    agent_name: String,
    memory_path: PathBuf,
}

#[async_trait]
impl Tool for AgentMemoryNoteTool {
    fn name(&self) -> &str {
        "save_agent_note"
    }

    fn description(&self) -> &str {
        "Save or remove a durable note in YOUR own persistent persona notebook (`memory.md`). \
         Use this ONLY for reusable role standards, user-defined criteria, domain findings, or lessons learned \
         that will help you in future sessions. NEVER save greetings, one-off chatter, or raw prompts."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["save", "remove"],
                    "description": "Whether to add a new bullet ('save', default) or delete matching obsolete bullets ('remove')."
                },
                "section": {
                    "type": "string",
                    "enum": [
                        "Role Standards & Rules",
                        "Domain Notes & Findings",
                        "Lessons & Pitfalls",
                        "Working Style"
                    ],
                    "description": "Target notebook section for 'save'."
                },
                "note": {
                    "type": "string",
                    "description": "Concise single-line durable note (<= 240 chars) for 'save', or substring to match for 'remove'."
                }
            },
            "required": ["note"]
        })
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("save")
            .trim()
            .to_ascii_lowercase();
        let note = args
            .get("note")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("missing 'note'"))?
            .to_string();
        let section = args
            .get("section")
            .and_then(|v| v.as_str())
            .unwrap_or("Role Standards & Rules")
            .to_string();
        let path = self.memory_path.clone();
        let agent_name = self.agent_name.clone();
        let agent_id = self.agent_id.clone();

        let outcome = tokio::task::spawn_blocking(move || match action.as_str() {
            "remove" => remove_agent_note_at(&path, &note),
            _ => append_agent_note_at(&path, &section, &note),
        })
        .await??;

        Ok(match outcome {
            AgentNoteOutcome::Added { section, bullet } => format!(
                "Saved note to {}'s persona memory ({agent_id}) under [{section}]: {bullet}",
                agent_name
            ),
            AgentNoteOutcome::Duplicate { section } => format!(
                "Already recorded in {}'s persona memory under [{section}]; skipped duplicate.",
                agent_name
            ),
            AgentNoteOutcome::Removed { count } => format!(
                "Removed {count} matching note(s) from {}'s persona memory.",
                agent_name
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_dedup_remove_and_backup_work_in_tempdir() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memory.md");

        let first = append_agent_note_at(
            &path,
            "Role Standards & Rules",
            "选品硬标准：$25-$80 / <800评论 / 3.8-4.4分 / 物流友好",
        )
        .unwrap();
        assert!(matches!(first, AgentNoteOutcome::Added { .. }));

        // Duplicate bullet is skipped.
        let dup = append_agent_note_at(
            &path,
            "Role Standards & Rules",
            "选品硬标准：$25-$80 / <800评论 / 3.8-4.4分 / 物流友好",
        )
        .unwrap();
        assert!(matches!(dup, AgentNoteOutcome::Duplicate { .. }));

        // Second section is lazily created.
        append_agent_note_at(
            &path,
            "踩坑",
            "避免只看 Best Sellers 头部大品牌，重点看中腰部机会",
        )
        .unwrap();

        let text = read_agent_memory_at(&path).unwrap();
        assert!(text.contains("## Role Standards & Rules"));
        assert!(text.contains("## Lessons & Pitfalls"));
        assert!(!text.contains("## Working Style"));
        assert!(backup_path_for(&path).exists());

        // Removing the sole bullet in a section prunes that empty section header.
        let removed = remove_agent_note_at(&path, "Best Sellers").unwrap();
        assert_eq!(removed, AgentNoteOutcome::Removed { count: 1 });
        let after = read_agent_memory_at(&path).unwrap();
        assert!(!after.contains("## Lessons & Pitfalls"));
        assert!(after.contains("选品硬标准"));
    }

    #[test]
    fn rejects_internal_channel_context_pollution() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memory.md");
        let err = append_agent_note_at(
            &path,
            "Domain Notes & Findings",
            "<channel_turn_context> Current run goal: @差评分析师 不是应该你上了嘛",
        )
        .unwrap_err();
        assert!(err.to_string().contains("refusing to save internal"));
    }

    #[test]
    fn format_prompt_combines_readonly_global_profile_and_agent_notes() {
        let global = "# User Profile & Preferences\n- Reply in Chinese.\n\n# Pending Notes\n- secret pending";
        let own = "## Role Standards & Rules\n- Always output 4-part review breakdown.";
        let rendered = format_agent_memory_prompt(Some(global), Some(own), true);
        assert!(rendered.contains("<shared_user_profile>"));
        assert!(rendered.contains("Reply in Chinese."));
        assert!(!rendered.contains("secret pending"));
        assert!(rendered.contains("<agent_persona_memory>"));
        assert!(rendered.contains("Always output 4-part review breakdown."));

        // When agent memory is disabled, own notebook is omitted while global profile stays.
        let disabled = format_agent_memory_prompt(Some(global), Some(own), false);
        assert!(disabled.contains("<shared_user_profile>"));
        assert!(!disabled.contains("<agent_persona_memory>"));
    }

    #[test]
    fn identity_block_and_get_my_history_reflect_agent_self_and_cross_room_runs() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path().join("hist.db").to_str().unwrap()).unwrap();
        let agent = crate::agent_registry::create(
            &storage,
            &AgentDef {
                id: "review-analyst".into(),
                name: "差评分析师".into(),
                description: "专注亚马逊 1-3 星差评挖掘".into(),
                skills: vec!["review-mining".into()],
                ..AgentDef::default()
            },
        )
        .unwrap();
        let peer = crate::agent_registry::create(
            &storage,
            &AgentDef {
                id: "selector".into(),
                name: "选品专家".into(),
                ..AgentDef::default()
            },
        )
        .unwrap();
        let store = crate::channel::ChannelStore::new(storage.clone());
        let team = store
            .create(crate::channel::CreateChannel {
                title: "跨境选品".into(),
                project_id: "__adhoc_chat__".into(),
                agent_ids: vec![peer.id.clone(), agent.id.clone()],
                lead_agent_id: peer.id.clone(),
            })
            .unwrap();

        let channels = list_agent_channels(&storage, &agent.id);
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0].title, "跨境选品");

        let identity = format_agent_identity_block(&agent, &agent.skills, &channels, true);
        assert!(identity.contains("Name: 差评分析师"));
        assert!(identity.contains("Description: 专注亚马逊 1-3 星差评挖掘"));
        assert!(identity.contains("Bound skills: review-mining"));
        assert!(identity.contains("#跨境选品 (Member)"));
        assert!(identity.contains("get_my_history"));
        assert!(identity.contains("save_agent_note"));

        // Record history for this agent (channel + direct) and for peer (must NOT leak!).
        crate::agent_registry::history::record(
            &storage,
            &crate::agent_registry::AgentHistoryEntry {
                agent_id: agent.id.clone(),
                session_id: team.session_id.clone(),
                trigger: "channel_turn".into(),
                input: "分析 ASIN B0TEST123 的差评".into(),
                output: "发现 3 个高频漏水缺陷".into(),
                success: true,
                ..Default::default()
            },
        )
        .unwrap();
        crate::agent_registry::history::record(
            &storage,
            &crate::agent_registry::AgentHistoryEntry {
                agent_id: peer.id.clone(),
                session_id: team.session_id.clone(),
                trigger: "channel_turn".into(),
                input: "peer private task".into(),
                output: "peer secret output".into(),
                success: true,
                ..Default::default()
            },
        )
        .unwrap();

        let digest =
            query_agent_activity_digest(&storage, &agent.id, &agent.name, 10, None).unwrap();
        assert!(digest.contains("Channel \"#跨境选品\""));
        assert!(digest.contains("B0TEST123"));
        assert!(digest.contains("高频漏水缺陷"));
        assert!(!digest.contains("peer secret output"));

        let filtered =
            query_agent_activity_digest(&storage, &agent.id, &agent.name, 10, Some("漏水"))
                .unwrap();
        assert!(filtered.contains("B0TEST123"));
    }
}
