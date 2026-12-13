pub mod archival_memory;
pub mod ask_user;
pub mod core_memory;
pub mod edit;
pub mod glob;
pub mod grep;
pub mod read_file;
pub mod recall_memory;
pub mod repl;
pub mod script;
pub mod shell;
pub mod skill;
pub mod subagent;
pub mod tavily_search;
pub mod todo;
pub mod webfetch;
pub mod write_file;

use crate::memory::MemoryManager;
use crate::types::{EventSender, FunctionSchema, ToolCall, ToolDefinition, ToolExecutionMode};
use anyhow::{Context, Result};
use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

const MAX_STATIC_REGISTRY_DEF_CACHE: usize = 128;

static STATIC_TOOL_DEF_CACHE: OnceLock<Mutex<HashMap<String, ToolDefinition>>> = OnceLock::new();
static STATIC_VALIDATOR_CACHE: OnceLock<Mutex<HashMap<String, Arc<jsonschema::Validator>>>> =
    OnceLock::new();
static STATIC_REGISTRY_DEFS_CACHE: OnceLock<
    Mutex<HashMap<String, (Arc<Vec<ToolDefinition>>, usize)>>,
> = OnceLock::new();

fn cached_static_tool_definition(tool: &dyn Tool) -> ToolDefinition {
    let cache = STATIC_TOOL_DEF_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let name = tool.name();
    if let Some(existing) = cache.lock().get(name) {
        return existing.clone();
    }
    let def = ToolDefinition {
        tool_type: "function".to_string(),
        function: FunctionSchema {
            name: tool.api_name(),
            description: tool.description().to_string(),
            parameters: canonicalize_json_object(&tool.parameters_schema()),
        },
    };
    cache.lock().insert(name.to_string(), def.clone());
    def
}

/// Try to acquire the MemoryManager lock with a timeout.
/// Returns `Ok(guard)` on success, or a JSON busy-message string to return to the LLM.
pub fn try_lock_memory(
    memory: &Arc<Mutex<MemoryManager>>,
) -> std::result::Result<parking_lot::MutexGuard<'_, MemoryManager>, String> {
    memory
        .try_lock_for(Duration::from_secs(3))
        .ok_or_else(|| {
            serde_json::json!({
                "error": "memory_store_busy",
                "message": "Memory store is temporarily busy (may be consolidating). Retry the same call in a moment — do NOT change the query or parameters."
            })
            .to_string()
        })
}

/// Callback for streaming tool progress updates.
pub type ToolUpdateFn = Arc<dyn Fn(&str) + Send + Sync>;

#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;

    /// Name sent to the LLM API in `tools[].function.name`.
    /// The OpenAI spec requires `^[a-zA-Z0-9_-]+$`.
    /// Default implementation sanitizes `self.name()`; override if the
    /// tool needs a custom API-facing name.
    fn api_name(&self) -> String {
        sanitize_tool_name(self.name())
    }

    fn description(&self) -> &str;
    fn parameters_schema(&self) -> Value;

    /// Execute the tool and return a complete result string.
    async fn execute(&self, args: Value) -> Result<String>;

    /// Execute with streaming progress updates and optional event sender.
    /// - `on_update`: fire-and-forget progress callback (e.g. for stdout streaming)
    /// - `event_sender`: channel to emit structured `AgentEvent`s back to the parent
    ///
    /// Default delegates to `execute`, ignoring both callbacks.
    async fn execute_with_stream(
        &self,
        args: Value,
        on_update: Option<ToolUpdateFn>,
        event_sender: Option<EventSender>,
    ) -> Result<String> {
        let _ = on_update;
        let _ = event_sender;
        self.execute(args).await
    }

    /// Per-tool execution mode override. `None` means use global config.
    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        None
    }

    /// Whether this tool uses `on_update` / `event_sender` in `execute_with_stream`.
    /// Non-streaming tools (the vast majority: read_file, grep, glob, edit, MCP, etc.)
    /// take a zero-channel fast path in `ToolOrchestrator`.
    fn supports_streaming(&self) -> bool {
        false
    }

    /// Whether this tool's `api_name`, `description`, and `parameters_schema`
    /// are immutable process-wide constants. Returning `true` allows
    /// `ToolRegistry` to share canonicalized `ToolDefinition`s, token counts,
    /// and compiled `jsonschema::Validator`s across all subagent spawns.
    fn has_static_schema(&self) -> bool {
        false
    }

    /// Optional grace window for cooperative cancellation in `ToolOrchestrator`.
    /// Tools managing child runtimes/tasks (`subagent`, `subagents`, `task_execute`)
    /// return `Some(duration)` so parent cancellation lets them complete async
    /// clean exit (process reap, JoinSet drain, transcript/SQLite flush) before drop.
    fn cancel_grace_period(&self) -> Option<Duration> {
        None
    }
}

/// Sanitize a tool name for the OpenAI-compatible `function.name` field.
/// Only `[a-zA-Z0-9_-]` are allowed; all other characters are
/// replaced with `_`.  Consecutive `_` are collapsed.
pub fn sanitize_tool_name(name: &str) -> String {
    let mapped: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    // Collapse multiple consecutive `_` into a single `_`.
    let mut collapsed = mapped;
    while collapsed.contains("__") {
        collapsed = collapsed.replace("__", "_");
    }
    collapsed
}

pub struct ToolRegistry {
    tools: HashMap<String, Box<dyn Tool>>,
    /// Map from API-sanitized name → internal tool name.
    /// `tool_definitions()` uses `api_name()` so the LLM sees sanitized
    /// names; tool calls coming back from the API carry the sanitized name
    /// and need to be routed to the correct internal tool.
    api_name_to_internal: HashMap<String, String>,
    /// Cached canonicalized & sorted `ToolDefinition`s plus precomputed rough
    /// token overhead, invalidated on `register`/`remove_all`.
    cached_definitions: Mutex<Option<(Arc<Vec<ToolDefinition>>, usize)>>,
    /// Cached `registry_fingerprint()`, invalidated on `register`/`remove_all`.
    cached_fingerprint: Mutex<Option<String>>,
    /// Compiled JSON Schema validators keyed by internal tool name (invalidated on mutation).
    cached_validators: Mutex<HashMap<String, Arc<jsonschema::Validator>>>,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self {
            tools: HashMap::new(),
            api_name_to_internal: HashMap::new(),
            cached_definitions: Mutex::new(None),
            cached_fingerprint: Mutex::new(None),
            cached_validators: Mutex::new(HashMap::new()),
        }
    }

    fn invalidate_caches(&self) {
        *self.cached_definitions.lock() = None;
        *self.cached_fingerprint.lock() = None;
        self.cached_validators.lock().clear();
    }

    pub fn with_defaults() -> Self {
        let mut registry = Self::new();
        registry.register(Box::new(read_file::ReadFileTool));
        registry.register(Box::new(write_file::WriteFileTool));
        registry.register(Box::new(edit::EditTool));
        registry.register(Box::new(grep::GrepTool));
        registry.register(Box::new(glob::GlobTool));
        registry.register(Box::new(shell::ShellTool::new()));
        registry.register(Box::new(repl::ReplTool::new()));
        registry.register(Box::new(webfetch::WebFetchTool::new()));
        if let Some(tool) = tavily_search::TavilySearchTool::from_env() {
            registry.register(Box::new(tool));
        }
        registry
    }

    pub fn register(&mut self, tool: Box<dyn Tool>) {
        let internal_name = tool.name().to_string();
        let api_name = tool.api_name();
        self.tools.insert(internal_name.clone(), tool);
        self.api_name_to_internal.insert(api_name, internal_name);
        self.invalidate_caches();
    }

    pub fn has(&self, name: &str) -> bool {
        self.tools.contains_key(name) || self.api_name_to_internal.contains_key(name)
    }

    /// Look up a tool by either its internal name or its API-sanitized name.
    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        // Fast path: direct internal name lookup.
        if let Some(t) = self.tools.get(name) {
            return Some(t.as_ref());
        }
        // Slow path: API name lookup.
        if let Some(internal) = self.api_name_to_internal.get(name) {
            return self.tools.get(internal).map(|t| t.as_ref());
        }
        None
    }

    /// Returns a fingerprint of the current registry contents (cached across turns).
    pub fn registry_fingerprint(&self) -> String {
        let mut cache = self.cached_fingerprint.lock();
        if let Some(ref fp) = *cache {
            return fp.clone();
        }
        let mut names: Vec<&str> = self.tools.keys().map(|s| s.as_str()).collect();
        names.sort_unstable();
        let fp = names.join("|");
        *cache = Some(fp.clone());
        fp
    }

    /// Zero-copy cached access to canonicalized, sorted tool definitions.
    /// Rebuilt only when tools are registered or removed.
    pub fn tool_definitions_arc(&self) -> Arc<Vec<ToolDefinition>> {
        self.tool_definitions_with_tokens().0
    }

    /// Cached `(definitions, serialized_token_estimate)` so callers avoid
    /// re-serializing 50+ tool schemas to JSON on every turn.
    pub fn tool_definitions_with_tokens(&self) -> (Arc<Vec<ToolDefinition>>, usize) {
        {
            let cache = self.cached_definitions.lock();
            if let Some((ref defs, tokens)) = *cache {
                return (defs.clone(), tokens);
            }
        }

        let all_static = !self.tools.is_empty()
            && self.tools.values().all(|t| t.has_static_schema());
        let static_fp = if all_static {
            let fp = self.registry_fingerprint();
            let global = STATIC_REGISTRY_DEFS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            if let Some((defs, tokens)) = global.lock().get(&fp) {
                let hit = (defs.clone(), *tokens);
                *self.cached_definitions.lock() = Some((hit.0.clone(), hit.1));
                return hit;
            }
            Some(fp)
        } else {
            None
        };

        let mut defs: Vec<_> = self
            .tools
            .values()
            .map(|t| {
                if t.has_static_schema() {
                    cached_static_tool_definition(t.as_ref())
                } else {
                    ToolDefinition {
                        tool_type: "function".to_string(),
                        function: FunctionSchema {
                            name: t.api_name(),
                            description: t.description().to_string(),
                            parameters: canonicalize_json_object(&t.parameters_schema()),
                        },
                    }
                }
            })
            .collect();
        defs.sort_by(|a, b| a.function.name.cmp(&b.function.name));
        let tokens = if defs.is_empty() {
            0
        } else {
            serde_json::to_string(&defs)
                .map(|s| crate::context::rough_token_count(&s))
                .unwrap_or(0)
        };
        let arc = Arc::new(defs);
        if let Some(fp) = static_fp {
            let global = STATIC_REGISTRY_DEFS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            let mut guard = global.lock();
            if guard.len() < MAX_STATIC_REGISTRY_DEF_CACHE {
                guard.insert(fp, (arc.clone(), tokens));
            }
        }
        *self.cached_definitions.lock() = Some((arc.clone(), tokens));
        (arc, tokens)
    }

    pub fn tool_definitions(&self) -> Vec<ToolDefinition> {
        (*self.tool_definitions_arc()).clone()
    }

    pub fn validate_args(&self, name: &str, args: &Value) -> Result<()> {
        let tool = self
            .get(name)
            .with_context(|| format!("tool '{name}' not found"))?;
        let internal_name = tool.name();

        let validator = if tool.has_static_schema() {
            let global = STATIC_VALIDATOR_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            let cached = global.lock().get(internal_name).cloned();
            match cached {
                Some(v) => v,
                None => {
                    let schema = tool.parameters_schema();
                    let compiled = Arc::new(
                        jsonschema::validator_for(&schema)
                            .context("failed to create JSON schema validator")?,
                    );
                    global
                        .lock()
                        .insert(internal_name.to_string(), compiled.clone());
                    compiled
                }
            }
        } else {
            let cached = self.cached_validators.lock().get(internal_name).cloned();
            match cached {
                Some(v) => v,
                None => {
                    let schema = tool.parameters_schema();
                    let compiled = Arc::new(
                        jsonschema::validator_for(&schema)
                            .context("failed to create JSON schema validator")?,
                    );
                    self.cached_validators
                        .lock()
                        .insert(internal_name.to_string(), compiled.clone());
                    compiled
                }
            }
        };

        if let Err(e) = validator.validate(args) {
            anyhow::bail!("validation failed for tool '{name}': {e}");
        }

        Ok(())
    }

    /// Execute all tool calls sequentially.
    pub async fn call_all(&self, calls: &[ToolCall]) -> Vec<String> {
        self.call_all_with_sender(calls, None).await
    }

    /// Execute all tool calls sequentially, forwarding events via sender.
    pub async fn call_all_with_sender(
        &self,
        calls: &[ToolCall],
        event_sender: Option<EventSender>,
    ) -> Vec<String> {
        let mut results = Vec::new();

        for call in calls {
            let result = self.call_one(call, None, event_sender.clone()).await;
            results.push(result);
        }

        results
    }

    /// Execute a single tool call with optional streaming callback and event sender.
    pub async fn call_one(
        &self,
        call: &ToolCall,
        on_update: Option<ToolUpdateFn>,
        event_sender: Option<EventSender>,
    ) -> String {
        let tool = match self.get(&call.function.name) {
            Some(t) => t,
            None => {
                return format!(
                    "Error: tool '{}' not found. Available tools: {}",
                    call.function.name,
                    self.list_names().join(", ")
                );
            }
        };

        let args: Value = match serde_json::from_str(&call.function.arguments) {
            Ok(v) => v,
            Err(e) => {
                return format!(
                    "Error: invalid JSON arguments for tool '{}': {}. Raw: {}",
                    call.function.name, e, call.function.arguments
                );
            }
        };

        if let Err(e) = self.validate_args(&call.function.name, &args) {
            return format!(
                "Error: argument validation failed for '{}': {}",
                call.function.name, e
            );
        }

        let name = call.function.name.clone();
        match tool
            .execute_with_stream(args, on_update, event_sender)
            .await
        {
            Ok(output) => output,
            Err(e) => {
                format!("Error executing tool '{}': {}", name, e)
            }
        }
    }

    /// Determine the execution mode for a batch of tool calls.
    /// If any tool in the batch has `execution_mode: Sequential`, the whole batch runs sequentially.
    pub fn resolve_execution_mode(
        &self,
        calls: &[ToolCall],
        global_mode: ToolExecutionMode,
    ) -> ToolExecutionMode {
        for call in calls {
            if let Some(tool) = self.get(&call.function.name)
                && let Some(mode) = tool.execution_mode()
                && mode == ToolExecutionMode::Sequential
            {
                return ToolExecutionMode::Sequential;
            }
        }
        global_mode
    }

    pub fn list_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.tools.keys().map(|s| s.as_str()).collect();
        names.sort_unstable();
        names
    }

    /// Build a registry from tool names using the factory. Unknown names are silently skipped.
    pub fn from_names(names: &[String]) -> Self {
        let mut registry = Self::new();
        for name in names {
            if let Some(tool) = build_tool_by_name(name) {
                registry.register(tool);
            }
        }
        registry
    }

    pub fn clone_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.tools.keys().cloned().collect();
        names.sort_unstable();
        names
    }

    /// Remove tools by name. Unknown names are silently ignored.
    /// Used to filter tools based on [`AgentMode`](crate::mode::AgentMode).
    pub fn remove_all(&mut self, names: &[&str]) {
        for name in names {
            if let Some(tool) = self.tools.remove(*name) {
                let api = tool.api_name();
                self.api_name_to_internal.remove(&api);
                continue;
            }
            // Also accept an API-sanitized name.
            if let Some(internal) = self.api_name_to_internal.remove(*name) {
                self.tools.remove(&internal);
            }
        }
        self.invalidate_caches();
    }
}

/// Factory: build a tool from its name. Returns None for unknown or memory tools
/// (which require Arc<Mutex<MemoryManager>> and can't be built from name alone).
pub fn build_tool_by_name(name: &str) -> Option<Box<dyn Tool>> {
    match name {
        "read_file" => Some(Box::new(read_file::ReadFileTool)),
        "write_file" => Some(Box::new(write_file::WriteFileTool)),
        "edit" => Some(Box::new(edit::EditTool)),
        "grep" => Some(Box::new(grep::GrepTool)),
        "glob" => Some(Box::new(glob::GlobTool)),
        "shell" | "bash" => Some(Box::new(shell::ShellTool::new())),
        "repl" => Some(Box::new(repl::ReplTool::new())),
        "ask_user" => Some(Box::new(ask_user::AskUserTool)),
        "webfetch" => Some(Box::new(webfetch::WebFetchTool::new())),
        "tavily_search" => {
            tavily_search::TavilySearchTool::from_env().map(|t| Box::new(t) as Box<dyn Tool>)
        }
        _ => None,
    }
}

/// Global main-chat memory tools backed by the user's normal/project Chat
/// `recall_memory`, `archival_memory`, and `core_memory`. Custom agents MUST NOT
/// inherit these — each custom agent is isolated to its own `get_my_history`
/// and `save_agent_note` (`memory.md`) tools.
pub const GLOBAL_CHAT_MEMORY_TOOLS: &[&str] = &[
    "core_memory_read",
    "core_memory_append",
    "core_memory_replace",
    "conversation_search",
    "conversation_search_date",
    "archival_memory_insert",
    "archival_memory_search",
    "archival_memory_delete",
];

pub fn register_memory_tools(registry: &mut ToolRegistry, memory: Arc<Mutex<MemoryManager>>) {
    registry.register(Box::new(core_memory::CoreMemoryReadTool::new(
        memory.clone(),
    )));
    registry.register(Box::new(core_memory::CoreMemoryAppendTool::new(
        memory.clone(),
    )));
    registry.register(Box::new(core_memory::CoreMemoryReplaceTool::new(
        memory.clone(),
    )));
    registry.register(Box::new(recall_memory::ConversationSearchTool::new(
        memory.clone(),
    )));
    registry.register(Box::new(recall_memory::ConversationSearchDateTool::new(
        memory.clone(),
    )));
    registry.register(Box::new(archival_memory::ArchivalMemoryInsertTool::new(
        memory.clone(),
    )));
    registry.register(Box::new(archival_memory::ArchivalMemorySearchTool::new(
        memory.clone(),
    )));
    registry.register(Box::new(archival_memory::ArchivalMemoryDeleteTool::new(
        memory,
    )));
}

/// Recursively canonicalize a JSON object by sorting keys alphabetically.
/// This ensures tool parameter schemas produce identical byte representations
/// across calls, which is critical for prompt cache hit rate.
fn canonicalize_json_object(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut canonical = serde_json::Map::new();
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for key in keys {
                canonical.insert(key.clone(), canonicalize_json_object(&map[key]));
            }
            serde_json::Value::Object(canonical)
        }
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.iter().map(canonicalize_json_object).collect())
        }
        _ => value.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_defaults_includes_repl() {
        let registry = ToolRegistry::with_defaults();
        assert!(registry.has("repl"));
    }

    #[test]
    fn remove_all_clears_has_and_definitions() {
        let mut registry = ToolRegistry::with_defaults();
        assert!(registry.has("write_file"));
        registry.remove_all(&["write_file", "shell"]);
        assert!(!registry.has("write_file"));
        assert!(!registry.has("shell"));
        let names: Vec<_> = registry
            .tool_definitions()
            .into_iter()
            .map(|d| d.function.name)
            .collect();
        assert!(!names.iter().any(|n| n == "write_file"));
        assert!(!names.iter().any(|n| n == "shell"));
    }

    #[tokio::test]
    async fn call_one_and_execution_mode_resolve_sanitized_api_names() {
        struct DottedSequentialTool;

        #[async_trait]
        impl Tool for DottedSequentialTool {
            fn name(&self) -> &str {
                "mcp.demo.tool"
            }

            fn description(&self) -> &str {
                "test tool with dotted name"
            }

            fn parameters_schema(&self) -> Value {
                serde_json::json!({"type": "object", "properties": {}})
            }

            async fn execute(&self, _args: Value) -> Result<String> {
                Ok("ok-sanitized".to_string())
            }

            fn execution_mode(&self) -> Option<ToolExecutionMode> {
                Some(ToolExecutionMode::Sequential)
            }
        }

        let mut registry = ToolRegistry::new();
        registry.register(Box::new(DottedSequentialTool));

        let call = ToolCall {
            id: "c1".into(),
            call_type: "function".into(),
            function: crate::types::FunctionCall {
                name: "mcp_demo_tool".into(),
                arguments: "{}".into(),
            },
        };

        assert_eq!(
            registry.resolve_execution_mode(std::slice::from_ref(&call), ToolExecutionMode::Parallel),
            ToolExecutionMode::Sequential
        );
        let out = registry.call_one(&call, None, None).await;
        assert_eq!(out, "ok-sanitized");
    }

    #[test]
    fn tool_definitions_arc_is_cached_and_invalidated_on_mutation() {
        let mut registry = ToolRegistry::with_defaults();
        let (defs1, tok1) = registry.tool_definitions_with_tokens();
        let (defs2, tok2) = registry.tool_definitions_with_tokens();
        assert!(Arc::ptr_eq(&defs1, &defs2), "repeated reads must hit cache");
        assert_eq!(tok1, tok2);
        assert!(tok1 > 0);

        registry.remove_all(&["glob"]);
        let (defs3, tok3) = registry.tool_definitions_with_tokens();
        assert!(!Arc::ptr_eq(&defs1, &defs3), "mutation must invalidate cache");
        assert!(tok3 < tok1);
    }

    #[test]
    fn global_chat_memory_tools_covers_every_registered_memory_tool() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mem_tools.db");
        let memory = Arc::new(Mutex::new(
            MemoryManager::new(db_path.to_str().unwrap(), "", 4000, None).unwrap(),
        ));
        let mut registry = ToolRegistry::new();
        register_memory_tools(&mut registry, memory);
        assert!(
            !registry.list_names().is_empty(),
            "register_memory_tools should register global chat memory tools"
        );
        registry.remove_all(GLOBAL_CHAT_MEMORY_TOOLS);
        assert!(
            registry.list_names().is_empty(),
            "GLOBAL_CHAT_MEMORY_TOOLS must strip every tool added by register_memory_tools, left: {:?}",
            registry.list_names()
        );
    }
}
