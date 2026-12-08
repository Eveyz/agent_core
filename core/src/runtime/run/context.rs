//! Context management — message construction, snapshots, and per-turn
//! context segment refresh.

use std::time::Duration;

use serde_json::Value;

use crate::config::MemoryMode;
use crate::context::ContextEngine as Context;
use crate::memory::{
    RECALL_HINT, RecallIntent, format_recall_results, intent_for_proactive, route_recall_intent,
};
use crate::types::{Message, Role};

use super::Run;

/// Per-Run cached static instruction files read once from disk.
pub(super) struct CachedDiskInstructions {
    pub frozen_sections: Vec<(String, String)>,
    /// Path-scoped `.agverse/rules/*.md` entries: `(name_lower, display_name, content)`.
    pub scoped_rules: Vec<(String, String, String)>,
}

impl Run {
    // ── Context management ────────────────────────────────────────

    pub(super) fn build_messages(&self) -> Vec<Message> {
        let mut messages = self.context.messages();
        for processor in &self.context_processors {
            messages = (processor.transform)(messages);
        }
        messages
    }

    pub(super) fn snapshot_messages_for_hook(&self, messages: &[Message]) -> Vec<Value> {
        messages
            .iter()
            .map(|m| {
                let content = m.content.as_deref().unwrap_or("");
                let preview = truncate_for_hook_preview(content);
                serde_json::json!({
                    "role": format!("{:?}", m.role),
                    "preview": preview
                })
            })
            .collect()
    }

    pub(super) async fn refresh_context_segments(&mut self) {
        // Segment 3: ENVIRONMENT — use working_dir if set
        let cwd = self.working_dir.clone().or_else(|| {
            std::env::current_dir()
                .ok()
                .and_then(|p| p.to_str().map(|s| s.to_string()))
        });
        let env_str = Context::build_environment_string(cwd.as_deref(), None, None);
        self.context.set_environment(&env_str);

        // Segment 4: TOOL CATALOG — use cached definitions + precomputed token
        // estimate so we never re-serialize 50+ schemas to JSON every turn.
        // Because `skill_run_script` is fixed-registered once at Run startup,
        // loading/deactivating skills never invalidates this Stable segment.
        let (tool_defs, tool_defs_tokens) = self.registry.tool_definitions_with_tokens();
        self.context
            .set_tool_definitions_tokens_precomputed(tool_defs_tokens);
        if let Some((_, ref cached)) = self.tool_catalog_cache {
            self.context.set_tool_catalog(cached);
        } else {
            let danger_map = super::build_danger_map(&tool_defs, &self.permission_policy);
            let tool_catalog = Context::build_tool_catalog_string(&tool_defs, &danger_map);
            self.context.set_tool_catalog(&tool_catalog);
        }

        // Segment 3 (Stable): PROJECT INSTRUCTIONS + slow-changing memory blocks
        // Segment 6 (Dynamic): ACTIVE MEMORY (path-scoped rules + per-turn recall)
        {
            let mut frozen_sections: Vec<(String, String)> = Vec::new();
            let mut dynamic_instructions: Vec<(String, String)> = Vec::new();
            let mut mem_str = String::new();

            let mode = self.brain.memory_mode();
            let mode_prompt = crate::prompt::memory_mode_prompt(&mode).trim();
            if !mode_prompt.is_empty() {
                frozen_sections.push(("Memory Mode".to_string(), mode_prompt.to_string()));
            }

            if mode != MemoryMode::Stateless {
                // Core memory blocks (SQLite) — freeze Turn-0 baseline in the
                // Stable prefix so mid-Run Core Memory edits never bust provider
                // KV-Cache; route any mid-Run delta to trailing dynamic memory
                // until a compaction boundary promotes the refreshed baseline.
                if let Some(ref mem_arc) = self.brain.memory {
                    if let Some(guard) = mem_arc.try_lock_for(Duration::from_secs(1)) {
                        let current_core = guard.core().to_nonempty_context_string();
                        route_core_memory_sections(
                            &mut self.baseline_core_memory,
                            &current_core,
                            &mut frozen_sections,
                            &mut dynamic_instructions,
                        );
                    }
                }

                // Load static disk instruction files (`agverse.md`, `AGENTS.md`,
                // `.agverse/rules/*.md`) ONCE per Run off the Tokio worker thread.
                if self.cached_disk_instructions.is_none() {
                    let cwd_clone = cwd.clone();
                    let loaded = tokio::task::spawn_blocking(move || {
                        load_disk_instructions(cwd_clone.as_deref())
                    })
                    .await
                    .unwrap_or(CachedDiskInstructions {
                        frozen_sections: Vec::new(),
                        scoped_rules: Vec::new(),
                    });
                    self.cached_disk_instructions = Some(loaded);
                }

                if let Some(ref disk) = self.cached_disk_instructions {
                    frozen_sections.extend(disk.frozen_sections.iter().cloned());

                    // Only scan recent conversation text if path-scoped rules actually exist.
                    if !disk.scoped_rules.is_empty() {
                        let conversation_text = self
                            .context
                            .raw_messages()
                            .iter()
                            .rev()
                            .take(5)
                            .filter_map(|m| m.content.as_deref())
                            .collect::<Vec<_>>()
                            .join("\n")
                            .to_lowercase();
                        for (name_lower, display_name, content) in &disk.scoped_rules {
                            if conversation_text.contains(name_lower.as_str()) {
                                dynamic_instructions
                                    .push((format!("Rule: {display_name}"), content.clone()));
                            }
                        }
                    }
                }

                if !dynamic_instructions.is_empty() {
                    mem_str.push_str(&format_instruction_sections(&dynamic_instructions));
                    mem_str.push_str("\n\n");
                }

                // Memory router (P2/P3): gate recall injection by intent + mode
                let last_user = self
                    .context
                    .raw_messages()
                    .iter()
                    .rev()
                    .find(|m| m.role == Role::User)
                    .and_then(|m| m.content.as_deref())
                    .map(str::to_string);

                let intent = intent_for_proactive(
                    route_recall_intent(last_user.as_deref()),
                    self.brain.proactive_recall_enabled(),
                );
                self.apply_recall_intent(&mut mem_str, last_user.as_deref(), intent)
                    .await;
            }

            self.context
                .set_project_instructions(&format_instruction_sections(&frozen_sections));
            self.context.set_active_memory(mem_str.trim());
        }

        // Segment 6: LOADED SKILLS — catalog + active skill content
        if let Some(ref sm) = self.skill_manager {
            let mut mgr = sm.lock();
            let sid = self.session_id.as_deref();
            let catalog = mgr.build_catalog_for(sid);
            let active = mgr.build_active_context_for(sid);
            let notes = mgr.drain_notes(sid);
            self.context.set_skill_catalog(&catalog);
            let mut skills_str = active;
            if !notes.is_empty() {
                if !skills_str.is_empty() {
                    skills_str.push_str("\n\n");
                }
                skills_str.push_str("### Skill activation notes\n");
                for note in notes {
                    skills_str.push_str(&format!("- {note}\n"));
                }
            }
            self.context.set_loaded_skills(&skills_str);
            drop(mgr);
            self.persist_active_skills_if_changed();
        }

        // Segment 7: EXECUTION PLAN — runtime phase dashboard + todos (+ optional goal)
        {
            let todos = self.session_todos();
            let list = todos.lock();
            self.execution.sync_from_todos(&list);
            let mut plan_str = String::new();

            if let Some(ref g) = self.goal {
                if !self.goal_completed {
                    plan_str.push_str(&format!(
                        "## PRIMARY GOAL (pinned)\n{g}\n\n\
                         Drive it to completion. Prefer tools over prose. \
                         If ambiguous, ask_user first.\n\n"
                    ));
                }
            }

            plan_str.push_str(&self.execution.to_injection(&list, self.mode));
            if let Some(line) = self
                .brain
                .todo_lists
                .parked_injection_line(self.session_id.as_deref())
            {
                plan_str.push('\n');
                plan_str.push_str(&line);
                plan_str.push('\n');
            }
            // Clear one-shot resume hint after it has been injected once.
            let _ = self.execution.take_resume_hint();

            if !plan_str.is_empty() {
                self.context.set_execution_plan(&plan_str);
            }
        }
    }

    /// Persist the session's explicitly requested skill list whenever it changes
    /// (via `@skill:`, auto-trigger, `skill_load`, or `skill_deactivate`).
    pub(super) fn persist_active_skills_if_changed(&mut self) {
        let (Some(sid), Some(sm), Some(sess_mgr)) = (
            self.session_id.as_deref(),
            self.skill_manager.as_ref(),
            self.session_manager.as_ref(),
        ) else {
            return;
        };
        let current = sm.lock().requested_skill_names_for(Some(sid));
        if current == self.last_persisted_skills {
            return;
        }
        if let Err(err) = sess_mgr.set_active_skills(sid, &current) {
            tracing::warn!(session_id = sid, error = %err, "failed to persist session active_skills");
            return;
        }
        self.last_persisted_skills = current;
    }

    /// Apply memory-router recall intent to the active memory string.
    /// Caches results per user query across tool-calling turns and offloads
    /// ONNX `embed_single` + SQLite search off Tokio async worker threads.
    async fn apply_recall_intent(
        &mut self,
        mem_str: &mut String,
        last_user: Option<&str>,
        intent: RecallIntent,
    ) {
        match intent {
            RecallIntent::None => {}
            RecallIntent::Hint => {
                mem_str.push_str(RECALL_HINT);
                mem_str.push('\n');
            }
            RecallIntent::AutoInject => {
                let Some(query) = last_user else {
                    return;
                };
                if let Some((ref cached_q, ref cached_block)) = self.cached_recall
                    && cached_q == query
                {
                    mem_str.push_str(cached_block);
                    return;
                }

                let Some(mem_arc) = self.brain.memory.clone() else {
                    mem_str.push_str(RECALL_HINT);
                    mem_str.push('\n');
                    return;
                };
                let Some(sid) = self.session_id.clone() else {
                    mem_str.push_str(RECALL_HINT);
                    mem_str.push('\n');
                    return;
                };

                let query_owned = query.to_string();
                let formatted_block = tokio::task::spawn_blocking(move || {
                    let model = mem_arc
                        .try_lock_for(Duration::from_secs(1))
                        .and_then(|m| m.embedding_model().cloned());
                    let embedding: Option<Vec<f32>> =
                        model.and_then(|model| model.embed_single(&query_owned).ok());

                    let Some(guard) = mem_arc.try_lock_for(Duration::from_secs(1)) else {
                        return format!("{RECALL_HINT}\n");
                    };
                    let results = if let Some(ref emb) = embedding {
                        guard
                            .search_conversation_for_session_precomputed(&sid, emb, &query_owned, 3)
                            .unwrap_or_else(|_| {
                                guard
                                    .search_conversation_for_session_keyword(&sid, &query_owned, 3)
                                    .unwrap_or_default()
                            })
                    } else {
                        guard
                            .search_conversation_for_session_keyword(&sid, &query_owned, 3)
                            .unwrap_or_default()
                    };

                    let formatted = format_recall_results(&results, 1200);
                    if formatted.is_empty() {
                        format!("{RECALL_HINT}\n")
                    } else {
                        format!("{formatted}\n")
                    }
                })
                .await
                .unwrap_or_else(|_| format!("{RECALL_HINT}\n"));

                mem_str.push_str(&formatted_block);
                self.cached_recall = Some((query.to_string(), formatted_block));
            }
        }
    }
}

fn load_disk_instructions(cwd: Option<&str>) -> CachedDiskInstructions {
    let mut frozen_sections = Vec::new();
    let mut scoped_rules = Vec::new();

    // 1. Global (cross-project — NOT the active project; slow-changing → frozen)
    let global_path = crate::paths::get_global_agverse_md_path();
    if let Ok(content) = std::fs::read_to_string(&global_path) {
        let injected = crate::memory::agverse_md::prepare_for_injection(
            &content,
            &crate::memory::agverse_md::InjectOptions::default(),
        );
        if !injected.is_empty() {
            frozen_sections.push(("Global Memory (cross-project)".to_string(), injected));
        }
    }

    let mut global_local_path = global_path;
    global_local_path.set_file_name("agverse.local.md");
    if let Ok(content) = std::fs::read_to_string(&global_local_path) {
        let injected = crate::memory::agverse_md::prepare_for_injection(
            &content,
            &crate::memory::agverse_md::InjectOptions {
                budget_chars: 1_500,
                pending_inject_max: 0,
            },
        );
        if !injected.is_empty() {
            frozen_sections.push((
                "Global User Preferences (cross-project)".to_string(),
                injected,
            ));
        }
    }

    // 2. Project root + rules directory
    if let Some(dir) = cwd {
        for name in &["agverse.md", "AGENTS.md"] {
            let path = std::path::Path::new(dir).join(name);
            if let Ok(content) = std::fs::read_to_string(&path) {
                let injected = if *name == "agverse.md" {
                    crate::memory::agverse_md::prepare_for_injection(
                        &content,
                        &crate::memory::agverse_md::InjectOptions {
                            budget_chars: 12_000,
                            pending_inject_max: 0,
                        },
                    )
                } else {
                    content.trim().to_string()
                };
                if !injected.is_empty() {
                    frozen_sections.push((format!("Project Instructions (cwd: {name})"), injected));
                }
                break;
            }
        }

        let local_path = std::path::Path::new(dir).join("agverse.local.md");
        if let Ok(content) = std::fs::read_to_string(&local_path) {
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                frozen_sections.push(("Project Local (cwd)".to_string(), trimmed.to_string()));
            }
        }

        let rules_dir = std::path::Path::new(dir).join(".agverse/rules");
        if rules_dir.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&rules_dir) {
                let mut rule_files: Vec<_> = entries
                    .filter_map(|e| e.ok())
                    .filter(|e| e.path().extension().is_some_and(|ext| ext == "md"))
                    .collect();
                rule_files.sort_by_key(|e| e.path());
                for entry in rule_files {
                    if let Ok(content) = std::fs::read_to_string(entry.path()) {
                        let path = entry.path();
                        let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("rule");
                        let name_lower = name.to_lowercase();
                        if name_lower == "global" || name_lower == "default" {
                            frozen_sections.push((format!("Rule: {name}"), content));
                        } else {
                            scoped_rules.push((name_lower, name.to_string(), content));
                        }
                    }
                }
            }
        }
    }

    CachedDiskInstructions {
        frozen_sections,
        scoped_rules,
    }
}

#[cfg(test)]
fn partition_cwd_instructions(
    dir: &str,
    conversation_text: &str,
) -> (Vec<(String, String)>, Vec<(String, String)>) {
    let loaded = load_disk_instructions(Some(dir));
    let mut frozen = Vec::new();
    for (k, v) in loaded.frozen_sections {
        if !k.starts_with("Global ") {
            frozen.push((k, v));
        }
    }
    let mut dynamic = Vec::new();
    for (name_lower, display_name, content) in loaded.scoped_rules {
        if conversation_text.contains(&name_lower) {
            dynamic.push((format!("Rule: {display_name}"), content));
        }
    }
    (frozen, dynamic)
}

/// Route Core Memory between the frozen Stable prefix (Turn-0 baseline) and
/// trailing dynamic `<context_injection>` (mid-Run mutations) so Core Memory
/// updates never invalidate provider KV-Cache mid-Run.
fn route_core_memory_sections(
    baseline_core_memory: &mut Option<String>,
    current_core: &str,
    frozen_sections: &mut Vec<(String, String)>,
    dynamic_instructions: &mut Vec<(String, String)>,
) {
    let baseline = baseline_core_memory.get_or_insert_with(|| current_core.to_string());
    if !baseline.is_empty() {
        frozen_sections.push(("Core Memory".to_string(), baseline.clone()));
    }
    if current_core != baseline.as_str() && !current_core.is_empty() {
        dynamic_instructions.push((
            "Core Memory (updated mid-run)".to_string(),
            current_core.to_string(),
        ));
    }
}

fn format_instruction_sections(sections: &[(String, String)]) -> String {
    if sections.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = sections
        .iter()
        .map(|(label, content)| format!("## {label}\n{content}"))
        .collect();
    format!("Project Instructions:\n{}", parts.join("\n\n"))
}

/// Truncate message content for hook/snapshot previews so JSON payloads
/// stay small. Keeps the first N chars and appends "… (truncated)" if the
/// original was longer.
fn truncate_for_hook_preview(content: &str) -> String {
    const MAX: usize = 200;
    if content.len() <= MAX {
        return content.to_string();
    }
    // Find the char boundary at or before MAX to avoid mid-char panic.
    let trunc_at = content
        .char_indices()
        .take(MAX)
        .last()
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(MAX)
        .min(content.len());
    format!("{}… (truncated)", &content[..trunc_at])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partition_cwd_routes_static_project_docs_to_frozen_and_scoped_rules_to_dynamic() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let agents_md = format!(
            "# Repo Guide\n{}\nMIDDLE_KEEP_SENTINEL\n{}",
            "Conventions line.\n".repeat(80),
            "Verification line.\n".repeat(80)
        );
        std::fs::write(root.join("AGENTS.md"), &agents_md).unwrap();
        std::fs::write(root.join("agverse.local.md"), "local override").unwrap();
        let rules_dir = root.join(".agverse/rules");
        std::fs::create_dir_all(&rules_dir).unwrap();
        std::fs::write(rules_dir.join("global.md"), "global rule body").unwrap();
        std::fs::write(rules_dir.join("default.md"), "default rule body").unwrap();
        std::fs::write(rules_dir.join("database.md"), "db migration rule").unwrap();
        std::fs::write(rules_dir.join("frontend.md"), "react rule").unwrap();

        let (frozen, dynamic) =
            partition_cwd_instructions(root.to_str().unwrap(), "fixing database schema");
        let frozen_str = format_instruction_sections(&frozen);
        let dynamic_str = format_instruction_sections(&dynamic);

        assert!(frozen_str.contains("MIDDLE_KEEP_SENTINEL"));
        assert!(frozen_str.contains("local override"));
        assert!(frozen_str.contains("global rule body"));
        assert!(frozen_str.contains("default rule body"));
        assert!(!frozen_str.contains("db migration rule"));
        assert!(dynamic_str.contains("db migration rule"));
        assert!(!dynamic_str.contains("react rule"));
    }

    #[test]
    fn core_memory_mid_run_mutation_preserves_stable_prefix_fingerprint() {
        let mut ctx = Context::new("identity", 32_000);
        let mut baseline: Option<String> = None;

        // Turn 0: capture initial Core Memory in frozen prefix.
        let mut frozen_t0 = Vec::new();
        let mut dynamic_t0 = Vec::new();
        route_core_memory_sections(
            &mut baseline,
            "User prefers Rust.",
            &mut frozen_t0,
            &mut dynamic_t0,
        );
        ctx.set_project_instructions(&format_instruction_sections(&frozen_t0));
        ctx.set_active_memory(&format_instruction_sections(&dynamic_t0));
        let fp_t0 = ctx.stable_prefix_fingerprint();
        assert!(dynamic_t0.is_empty());

        // Turn 1: agent mutates Core Memory mid-Run — frozen prefix MUST stay byte-identical.
        let mut frozen_t1 = Vec::new();
        let mut dynamic_t1 = Vec::new();
        route_core_memory_sections(
            &mut baseline,
            "User prefers Rust.\nAlways run cargo test.",
            &mut frozen_t1,
            &mut dynamic_t1,
        );
        ctx.set_project_instructions(&format_instruction_sections(&frozen_t1));
        ctx.set_active_memory(&format_instruction_sections(&dynamic_t1));
        let fp_t1 = ctx.stable_prefix_fingerprint();
        assert_eq!(
            fp_t0, fp_t1,
            "mid-run Core Memory edit must not bust KV-Cache"
        );
        let dynamic_str = format_instruction_sections(&dynamic_t1);
        assert!(dynamic_str.contains("Always run cargo test."));

        // Compaction boundary resets baseline, promoting updated Core Memory into Stable prefix.
        baseline = None;
        let mut frozen_t2 = Vec::new();
        let mut dynamic_t2 = Vec::new();
        route_core_memory_sections(
            &mut baseline,
            "User prefers Rust.\nAlways run cargo test.",
            &mut frozen_t2,
            &mut dynamic_t2,
        );
        assert!(dynamic_t2.is_empty());
        assert!(format_instruction_sections(&frozen_t2).contains("Always run cargo test."));
    }
}
