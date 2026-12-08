use crate::skills::SkillManager;
use crate::tools::Tool;
use anyhow::Result;
use parking_lot::Mutex;
use serde_json::Value;
use std::sync::Arc;

pub fn register_skill_tools(
    registry: &mut crate::tools::ToolRegistry,
    manager: Arc<Mutex<SkillManager>>,
) {
    registry.register(Box::new(SkillListTool::new(manager.clone())));
    registry.register(Box::new(SkillSearchTool::new(manager.clone())));
    registry.register(Box::new(SkillLoadTool::new(manager.clone())));
    register_skill_resource_tools(registry, manager.clone());
    registry.register(Box::new(SkillDeactivateTool::new(manager.clone())));
    registry.register(Box::new(SkillReloadTool::new(manager)));
}

/// Register the fixed `skill_run_script` proxy tool (Build mode only).
/// Because this single tool stays registered for the lifetime of a Run,
/// activating/deactivating skills with scripts never mutates `ToolRegistry`
/// or busts the prompt KV cache.
pub fn register_skill_script_tool(
    registry: &mut crate::tools::ToolRegistry,
    manager: Arc<Mutex<SkillManager>>,
    supervisor: Option<Arc<Mutex<crate::runtime::ProcessSupervisor>>>,
) {
    let mut tool = crate::tools::script::SkillRunScriptTool::new(manager);
    if let Some(sup) = supervisor {
        tool = tool.with_supervisor(sup);
    }
    registry.register(Box::new(tool));
}

struct SkillSearchTool {
    manager: Arc<Mutex<SkillManager>>,
}

impl SkillSearchTool {
    fn new(manager: Arc<Mutex<SkillManager>>) -> Self {
        Self { manager }
    }
}

fn tokenize_search_query(query: &str) -> Vec<String> {
    let mut tokens: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    tokens.sort();
    tokens.dedup();
    tokens
}

fn score_skill_match(
    skill: &crate::skills::SkillManifest,
    query_lower: &str,
    tokens: &[String],
) -> Option<(bool, u32)> {
    let name_l = skill.name.to_lowercase();
    let desc_l = skill.description.to_lowercase();
    let tags_l: Vec<String> = skill.tags.iter().map(|t| t.to_lowercase()).collect();
    let triggers_l: Vec<String> = skill.triggers.iter().map(|t| t.to_lowercase()).collect();
    let read_when_l: Vec<String> = skill.read_when.iter().map(|t| t.to_lowercase()).collect();

    let mut score = 0u32;

    if name_l == query_lower {
        score += 100;
    } else if name_l.contains(query_lower) {
        score += 45;
    }
    if triggers_l.iter().any(|t| t.contains(query_lower)) {
        score += 30;
    }
    if tags_l.iter().any(|t| t.contains(query_lower)) {
        score += 25;
    }
    if desc_l.contains(query_lower) {
        score += 15;
    }
    if read_when_l.iter().any(|r| r.contains(query_lower)) {
        score += 15;
    }

    if tokens.is_empty() {
        return (score > 0).then_some((true, score));
    }

    let mut matched_tokens = 0usize;
    for tok in tokens {
        let mut tok_score = 0u32;
        if name_l.contains(tok) {
            tok_score += 14;
        }
        if triggers_l.iter().any(|t| t.contains(tok)) {
            tok_score += 10;
        }
        if tags_l.iter().any(|t| t.contains(tok)) {
            tok_score += 8;
        }
        if read_when_l.iter().any(|r| r.contains(tok)) {
            tok_score += 5;
        }
        if desc_l.contains(tok) {
            tok_score += 4;
        }
        if tok_score > 0 {
            matched_tokens += 1;
            score += tok_score;
        }
    }

    if matched_tokens == 0 && score == 0 {
        return None;
    }
    let matched_all = matched_tokens == tokens.len();
    let min_required = tokens.len().div_ceil(2);
    if matched_all || matched_tokens >= min_required || score >= 15 {
        Some((matched_all, score))
    } else {
        None
    }
}

#[async_trait::async_trait]
impl Tool for SkillSearchTool {
    fn name(&self) -> &str {
        "skill_search"
    }

    fn description(&self) -> &str {
        "Search skill names, descriptions, tags, triggers, and read_when hints without loading skill bodies. \
Supports multi-word queries ranked by relevance."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {"query": {"type": "string"}},
            "required": ["query"]
        })
    }

    fn has_static_schema(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let sid = session_scope(&args).map(ToOwned::to_owned);
        let query = args["query"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing 'query'"))?
            .trim()
            .to_lowercase();
        if query.is_empty() {
            anyhow::bail!("query must not be empty");
        }
        let tokens = tokenize_search_query(&query);
        let manager = self.manager.clone();
        // Offload manifest rescan (mtime-cached) + scoring off the Tokio worker thread.
        tokio::task::spawn_blocking(move || -> Result<String> {
            let mut mgr = manager.lock();
            let _ = mgr.reload_preserving_active()?;
            let mut scored: Vec<(bool, u32, u32, String, String)> = Vec::new();
            for (skill, source) in mgr.list_with_sources() {
                let is_active = mgr.is_active_for(sid.as_deref(), &skill.name);
                if let Some((matched_all, score)) = score_skill_match(skill, &query, &tokens) {
                    let badge = if is_active {
                        " [ACTIVE]"
                    } else if skill.disable_model_invocation {
                        " [user-only: @skill]"
                    } else {
                        ""
                    };
                    scored.push((
                        matched_all,
                        score,
                        skill.priority,
                        skill.name.clone(),
                        format!(
                            "- {}{}: {} [source: {}]",
                            skill.name,
                            badge,
                            skill.description,
                            source.display()
                        ),
                    ));
                }
            }
            let any_full = scored.iter().any(|(all, _, _, _, _)| *all);
            if any_full {
                scored.retain(|(all, _, _, _, _)| *all);
            }
            scored.sort_by(|a, b| {
                b.1.cmp(&a.1)
                    .then_with(|| b.2.cmp(&a.2))
                    .then_with(|| a.3.cmp(&b.3))
            });
            scored.truncate(20);
            if scored.is_empty() {
                Ok(format!("No skills matched '{query}'."))
            } else {
                let lines: Vec<String> =
                    scored.into_iter().map(|(_, _, _, _, line)| line).collect();
                Ok(format!("Matching skills:\n{}", lines.join("\n")))
            }
        })
        .await?
    }
}

pub fn register_skill_resource_tools(
    registry: &mut crate::tools::ToolRegistry,
    manager: Arc<Mutex<SkillManager>>,
) {
    registry.register(Box::new(SkillListResourcesTool::new(manager.clone())));
    registry.register(Box::new(SkillReadResourceTool::new(manager)));
}

// ── Skill resources ────────────────────────────────────────────────

struct SkillListResourcesTool {
    manager: Arc<Mutex<SkillManager>>,
}

impl SkillListResourcesTool {
    fn new(manager: Arc<Mutex<SkillManager>>) -> Self {
        Self { manager }
    }
}

#[async_trait::async_trait]
impl Tool for SkillListResourcesTool {
    fn name(&self) -> &str {
        "skill_list_resources"
    }

    fn description(&self) -> &str {
        "List indexed templates, references, assets, and subskill files for a skill."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "required": ["name"]
        })
    }

    fn has_static_schema(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let name = args["name"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing 'name'"))?
            .to_string();
        let manager = self.manager.clone();
        tokio::task::spawn_blocking(move || -> Result<String> {
            let mgr = manager.lock();
            if mgr.find_by_name(&name).is_none() {
                return Ok(format!("Skill '{name}' not found."));
            }
            let resources = mgr.discover_resources(&name);
            if resources.is_empty() {
                return Ok(format!("Skill '{name}' has no indexed resources."));
            }
            let mut out = format!("Resources for skill '{name}':\n");
            for (relative, _) in resources {
                out.push_str(&format!("- {relative}\n"));
            }
            Ok(out)
        })
        .await?
    }
}

struct SkillReadResourceTool {
    manager: Arc<Mutex<SkillManager>>,
}

impl SkillReadResourceTool {
    fn new(manager: Arc<Mutex<SkillManager>>) -> Self {
        Self { manager }
    }
}

#[async_trait::async_trait]
impl Tool for SkillReadResourceTool {
    fn name(&self) -> &str {
        "skill_read_resource"
    }

    fn description(&self) -> &str {
        "Read one UTF-8 resource using a skill name and a skill-relative path. \
Large resources are capped at 200 lines / 32 KB by default; pass `offset` + `limit` or `end_line` to read targeted slices."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "path": {"type": "string", "description": "Relative path such as references/api.md"},
                "offset": {"type": "integer", "minimum": 1, "description": "Optional 1-based start line"},
                "limit": {"type": "integer", "minimum": 1, "description": "Optional maximum lines to read (default 200)"},
                "end_line": {"type": "integer", "minimum": 1, "description": "Optional 1-based inclusive end line"}
            },
            "required": ["name", "path"]
        })
    }

    fn has_static_schema(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let name = args["name"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing 'name'"))?
            .to_string();
        let path = args["path"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing 'path'"))?
            .to_string();
        let offset = args
            .get("offset")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);
        let end_line = args
            .get("end_line")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);

        // Resolve & jail-check under lock, then drop lock before blocking file I/O.
        let resolved = self.manager.lock().resolve_resource_path(&name, &path)?;
        let label = format!("{name}:{path}");
        tokio::task::spawn_blocking(move || {
            crate::skills::read_resource_file_bounded(&resolved, &label, offset, limit, end_line)
        })
        .await?
    }
}

/// Session scope injected by the tool orchestrator (`_session_id`).
fn session_scope(args: &Value) -> Option<&str> {
    args.get("_session_id").and_then(|v| v.as_str())
}

// ── SkillListTool ────────────────────────────────────────────────────

struct SkillListTool {
    manager: Arc<Mutex<SkillManager>>,
}

impl SkillListTool {
    fn new(manager: Arc<Mutex<SkillManager>>) -> Self {
        Self { manager }
    }
}

#[async_trait::async_trait]
impl Tool for SkillListTool {
    fn name(&self) -> &str {
        "skill_list"
    }

    fn description(&self) -> &str {
        "List all available skills with names, descriptions, triggers, and active status. \
Use when the compact Skill Catalog is truncated or you need full discovery before skill_load."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({"type": "object", "properties": {}, "required": []})
    }

    fn has_static_schema(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let sid = session_scope(&args).map(ToOwned::to_owned);
        let manager = self.manager.clone();
        tokio::task::spawn_blocking(move || -> Result<String> {
            let mut mgr = manager.lock();
            let _ = mgr.reload_preserving_active()?;
            let skills = mgr.list_with_sources();
            if skills.is_empty() {
                return Ok(
                    "No skills available. Create SKILL.md files in .agent/skills/ to add skills."
                        .to_string(),
                );
            }

            let mut out = String::from("Available skills:\n");
            for (skill, source) in skills {
                let active = if mgr.is_active_for(sid.as_deref(), &skill.name) {
                    " [ACTIVE]"
                } else if skill.disable_model_invocation {
                    " [user-only: @skill]"
                } else {
                    ""
                };
                let triggers = if skill.triggers.is_empty() {
                    String::new()
                } else {
                    format!(" (triggers: {})", skill.triggers.join(", "))
                };
                out.push_str(&format!(
                    "- {}{}{}: {} [source: {}]\n",
                    skill.name,
                    active,
                    triggers,
                    skill.description,
                    source.display()
                ));
            }
            if !mgr.diagnostics().is_empty() {
                out.push_str(&format!(
                    "\n{} skill entries were skipped or shadowed:\n",
                    mgr.diagnostics().len()
                ));
                for diagnostic in mgr.diagnostics().iter().take(10) {
                    out.push_str(&format!(
                        "- {}: {}\n",
                        diagnostic.path.display(),
                        diagnostic.message
                    ));
                }
            }
            out.push_str("\nUse skill_load <name> to activate a skill.");
            Ok(out)
        })
        .await?
    }
}

// ── SkillLoadTool ────────────────────────────────────────────────────

struct SkillLoadTool {
    manager: Arc<Mutex<SkillManager>>,
}

impl SkillLoadTool {
    fn new(manager: Arc<Mutex<SkillManager>>) -> Self {
        Self { manager }
    }
}

#[async_trait::async_trait]
impl Tool for SkillLoadTool {
    fn name(&self) -> &str {
        "skill_load"
    }

    fn description(&self) -> &str {
        "Load a skill by name when its catalog description/triggers clearly match the \
current task. Prefer one skill per task; do not load speculative stacks. \
Args: name (string). Injects the skill body into context for subsequent turns."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "description": "Skill name to load"}
            },
            "required": ["name"]
        })
    }

    fn has_static_schema(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let sid = session_scope(&args);
        let name = args["name"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing 'name'"))?;
        let mut mgr = self.manager.lock();

        let (version, description, disable_model) = match mgr.find_by_name(name) {
            Some(m) => (
                m.version.clone(),
                m.description.clone(),
                m.disable_model_invocation,
            ),
            None => return Ok(format!("Skill '{name}' not found.")),
        };

        if disable_model && !mgr.is_active_for(sid, name) {
            return Ok(format!(
                "Skill '{name}' has `disable-model-invocation: true` and cannot be loaded autonomously. \
Ask the user to invoke it explicitly with `@skill:{name}`."
            ));
        }

        let plan = match mgr.activation_plan(name) {
            Ok(plan) => plan,
            Err(error) => return Ok(format!("Skill '{name}' could not be activated: {error}")),
        };
        if !mgr.activate_for(sid, name) {
            return Ok(format!("Skill '{name}' could not be activated."));
        }

        // Return a compact activation receipt instead of duplicating the full
        // SKILL.md body in conversation history — the full body (with deps,
        // assets, and scripts) is injected once into the `Loaded Skills` dynamic
        // context segment on the immediately following model turn and freed
        // cleanly upon `skill_deactivate`.
        let deps: Vec<&String> = plan.iter().filter(|s| s.as_str() != name).collect();
        let asset_count: usize = plan.iter().map(|s| mgr.discover_assets(s).len()).sum();
        let script_names: Vec<String> = plan
            .iter()
            .flat_map(|s| {
                mgr.discover_scripts(s)
                    .into_iter()
                    .map(move |sc| format!("{s}/{}", sc.name))
            })
            .collect();

        let mut receipt = format!(
            "Skill '{}' (v{}) activated.\nDescription: {}",
            name, version, description
        );
        if !deps.is_empty() {
            let dep_list: Vec<&str> = deps.iter().map(|s| s.as_str()).collect();
            receipt.push_str(&format!("\nDependencies activated: {}", dep_list.join(", ")));
        }
        if asset_count > 0 {
            receipt.push_str(&format!(
                "\nAssets indexed: {asset_count} file(s) (read on demand via `skill_read_resource`)."
            ));
        }
        if !script_names.is_empty() {
            receipt.push_str(&format!(
                "\nScripts available (via `skill_run_script`): {}",
                script_names.join(", ")
            ));
        }
        receipt.push_str(
            "\nFull instructions are now injected in the Loaded Skills context segment for this and subsequent turns. Call `skill_deactivate` when done.",
        );
        Ok(receipt)
    }
}

// ── SkillDeactivateTool ──────────────────────────────────────────────

struct SkillDeactivateTool {
    manager: Arc<Mutex<SkillManager>>,
}

impl SkillDeactivateTool {
    fn new(manager: Arc<Mutex<SkillManager>>) -> Self {
        Self { manager }
    }
}

#[async_trait::async_trait]
impl Tool for SkillDeactivateTool {
    fn name(&self) -> &str {
        "skill_deactivate"
    }

    fn description(&self) -> &str {
        "Deactivate a previously loaded skill to remove it from context. \
Args: name (string). Use 'all' to deactivate all active skills."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "description": "Skill name or 'all'"}
            },
            "required": ["name"]
        })
    }

    fn has_static_schema(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let sid = session_scope(&args);
        let name = args["name"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing 'name'"))?;
        let mut mgr = self.manager.lock();

        if name == "all" {
            let count = mgr.active_skill_names_for(sid).len();
            mgr.deactivate_all_for(sid);
            return Ok(format!("Deactivated all {} active skills.", count));
        }

        if mgr.deactivate_for(sid, name) {
            Ok(format!("Skill '{}' deactivated.", name))
        } else {
            Ok(format!("Skill '{}' was not active.", name))
        }
    }
}

// ── SkillReloadTool ──────────────────────────────────────────────────

struct SkillReloadTool {
    manager: Arc<Mutex<SkillManager>>,
}

impl SkillReloadTool {
    fn new(manager: Arc<Mutex<SkillManager>>) -> Self {
        Self { manager }
    }
}

#[async_trait::async_trait]
impl Tool for SkillReloadTool {
    fn name(&self) -> &str {
        "skill_reload"
    }

    fn description(&self) -> &str {
        "Rescan all skill directories and reload manifests. \
Use this after adding or modifying SKILL.md files. Active skills are preserved."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({"type": "object", "properties": {}, "required": []})
    }

    fn has_static_schema(&self) -> bool {
        true
    }

    async fn execute(&self, _args: Value) -> Result<String> {
        let manager = self.manager.clone();
        tokio::task::spawn_blocking(move || -> Result<String> {
            let mut mgr = manager.lock();
            let (count, reactivated) = mgr.reload_preserving_active()?;
            Ok(format!(
                "Reloaded {} skills from disk. {} previously active skills restored.",
                count, reactivated
            ))
        })
        .await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn resource_manager() -> (tempfile::TempDir, Arc<Mutex<SkillManager>>) {
        let dir = tempfile::tempdir().unwrap();
        let skill = dir.path().join("docs");
        fs::create_dir_all(skill.join("references")).unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: docs\ndescription: docs\n---\nBody\n",
        )
        .unwrap();
        fs::write(skill.join("references/guide.md"), "Guide").unwrap();
        let mut manager = SkillManager::new(dir.path().to_path_buf());
        manager.scan().unwrap();
        (dir, Arc::new(Mutex::new(manager)))
    }

    #[tokio::test]
    async fn resource_read_is_contained_but_does_not_require_global_activation_state() {
        let (_dir, manager) = resource_manager();
        let tool = SkillReadResourceTool::new(manager.clone());
        let args = serde_json::json!({
            "name": "docs",
            "path": "references/guide.md",
            "_session_id": "s1"
        });
        assert_eq!(tool.execute(args).await.unwrap(), "Guide");
    }

    #[tokio::test]
    async fn resource_list_is_stable_and_relative() {
        let (_dir, manager) = resource_manager();
        let tool = SkillListResourcesTool::new(manager);
        let output = tool
            .execute(serde_json::json!({"name": "docs"}))
            .await
            .unwrap();
        assert!(output.contains("references/guide.md"));
        assert!(!output.contains("/tmp/"));
    }

    #[tokio::test]
    async fn search_finds_skill_without_loading_its_body() {
        let (_dir, manager) = resource_manager();
        let tool = SkillSearchTool::new(manager.clone());
        let output = tool
            .execute(serde_json::json!({"query": "docs"}))
            .await
            .unwrap();
        assert!(output.contains("docs"));
        assert!(!manager.lock().is_active("docs"));
    }

    #[tokio::test]
    async fn search_picks_up_skill_added_after_initial_scan() {
        let (dir, manager) = resource_manager();
        let tool = SkillSearchTool::new(manager.clone());
        let before = tool
            .execute(serde_json::json!({"query": "fresh"}))
            .await
            .unwrap();
        assert!(before.contains("No skills matched"));

        let skill = dir.path().join("fresh");
        fs::create_dir_all(&skill).unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: fresh\ndescription: brand new skill\n---\nBody\n",
        )
        .unwrap();

        let after = tool
            .execute(serde_json::json!({"query": "fresh"}))
            .await
            .unwrap();
        assert!(
            after.contains("fresh"),
            "expected rescan to find new skill, got: {after}"
        );
    }

    #[tokio::test]
    async fn skill_load_returns_compact_receipt_without_duplicating_body() {
        let dir = tempfile::tempdir().unwrap();
        let skill = dir.path().join("big-skill");
        fs::create_dir_all(&skill).unwrap();
        let sentinel = "UNIQUE_BODY_SENTINEL_DO_NOT_DOUBLE_INJECT";
        fs::write(
            skill.join("SKILL.md"),
            format!("---\nname: big-skill\ndescription: Big guide\n---\n{sentinel}\n"),
        )
        .unwrap();
        let mut manager = SkillManager::new(dir.path().to_path_buf());
        manager.scan().unwrap();
        let manager = Arc::new(Mutex::new(manager));

        let tool = SkillLoadTool::new(manager.clone());
        let receipt = tool
            .execute(serde_json::json!({"name": "big-skill", "_session_id": "s1"}))
            .await
            .unwrap();
        assert!(receipt.contains("activated"));
        assert!(
            !receipt.contains(sentinel),
            "skill_load receipt must not duplicate full body (injected via Loaded Skills segment): {receipt}"
        );
        // Full body IS present in active context segment
        let active_ctx = manager.lock().build_active_context_for(Some("s1"));
        assert!(active_ctx.contains(sentinel));
    }

    #[tokio::test]
    async fn skill_load_blocks_disable_model_invocation_skill() {
        let dir = tempfile::tempdir().unwrap();
        let skill = dir.path().join("deploy-prod");
        fs::create_dir_all(&skill).unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: deploy-prod\ndescription: Prod deploy\ndisable-model-invocation: true\n---\nDanger\n",
        )
        .unwrap();
        let mut manager = SkillManager::new(dir.path().to_path_buf());
        manager.scan().unwrap();
        let manager = Arc::new(Mutex::new(manager));

        let tool = SkillLoadTool::new(manager.clone());
        let resp = tool
            .execute(serde_json::json!({"name": "deploy-prod", "_session_id": "s1"}))
            .await
            .unwrap();
        assert!(resp.contains("disable-model-invocation"));
        assert!(!manager.lock().is_active_for(Some("s1"), "deploy-prod"));

        // Explicit user @skill: mention still activates it
        let (activated, _) = manager
            .lock()
            .activate_mentions_in(Some("s1"), "run @skill:deploy-prod now");
        assert_eq!(activated, vec!["deploy-prod".to_string()]);
        assert!(manager.lock().is_active_for(Some("s1"), "deploy-prod"));
    }

    #[tokio::test]
    async fn search_supports_multi_word_relevance_ranking() {
        let dir = tempfile::tempdir().unwrap();
        let s1 = dir.path().join("rust-patterns");
        fs::create_dir_all(&s1).unwrap();
        fs::write(
            s1.join("SKILL.md"),
            "---\nname: rust-patterns\ndescription: Idiomatic Rust patterns for async and error handling\ntags: [rust, concurrency]\n---\nBody\n",
        )
        .unwrap();
        let s2 = dir.path().join("python-lint");
        fs::create_dir_all(&s2).unwrap();
        fs::write(
            s2.join("SKILL.md"),
            "---\nname: python-lint\ndescription: Lint python code\n---\nBody\n",
        )
        .unwrap();
        let mut manager = SkillManager::new(dir.path().to_path_buf());
        manager.scan().unwrap();
        let tool = SkillSearchTool::new(Arc::new(Mutex::new(manager)));

        // Non-contiguous multi-word query previously returned 0 results
        let out = tool
            .execute(serde_json::json!({"query": "rust async error"}))
            .await
            .unwrap();
        assert!(out.contains("rust-patterns"), "got: {out}");
        assert!(!out.contains("python-lint"));
    }

    #[tokio::test]
    async fn resource_read_supports_pagination_and_rejects_binary() {
        let dir = tempfile::tempdir().unwrap();
        let skill = dir.path().join("ref");
        fs::create_dir_all(skill.join("references")).unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: ref\ndescription: ref\n---\nBody\n",
        )
        .unwrap();
        let many_lines: String = (1..=260).map(|i| format!("line-{i}\n")).collect();
        fs::write(skill.join("references/big.txt"), many_lines).unwrap();
        fs::write(skill.join("references/bin.dat"), b"PNG\0\x01\x02").unwrap();

        let mut manager = SkillManager::new(dir.path().to_path_buf());
        manager.scan().unwrap();
        let tool = SkillReadResourceTool::new(Arc::new(Mutex::new(manager)));

        // Default read caps at 200 lines
        let head = tool
            .execute(serde_json::json!({"name": "ref", "path": "references/big.txt"}))
            .await
            .unwrap();
        assert!(head.contains("[Lines 1-200 of 260 in 'ref:references/big.txt']"));
        assert!(head.contains("offset=201"));

        // Explicit slice reads exact range
        let slice = tool
            .execute(serde_json::json!({
                "name": "ref",
                "path": "references/big.txt",
                "offset": 250,
                "end_line": 255
            }))
            .await
            .unwrap();
        assert!(slice.contains("[Lines 250-255 of 260 in 'ref:references/big.txt']"));
        assert!(slice.contains("250\tline-250"));
        assert!(slice.contains("255\tline-255"));

        // Binary resource is rejected cleanly
        let err = tool
            .execute(serde_json::json!({"name": "ref", "path": "references/bin.dat"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("binary"));
    }
}
