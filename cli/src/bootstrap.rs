//! Shared runtime bootstrap for REPL and one-shot modes.

use crate::state::CliState;
use agent_core::{
    Brain, McpClientManager, PermissionMode, RunManager, SessionManager, TaskBoard, TodoList,
    ToolExecutionMode, load_or_init_default, tasks,
};
use parking_lot::Mutex;
use std::path::Path;
use std::sync::Arc;

pub struct BootstrapOptions {
    /// Override config path (default: `~/.agverse/config.toml`).
    pub config_path: Option<std::path::PathBuf>,
    /// Optional model key from config (`provider/model`).
    pub model: Option<String>,
    /// Optional permission mode override.
    pub permission: Option<PermissionMode>,
    /// Tool execution mode (defaults to Parallel).
    pub tool_mode: ToolExecutionMode,
    /// Register the logging hook.
    pub enable_hooks: bool,
    /// Register DryRunHook — LLM runs, tools are vetoed.
    pub dry_run: bool,
    /// Isolated mode: skip MCP servers, force Stateless memory & disable reflector.
    pub isolated: bool,
}

impl Default for BootstrapOptions {
    fn default() -> Self {
        Self {
            config_path: None,
            model: None,
            permission: None,
            tool_mode: ToolExecutionMode::Parallel,
            enable_hooks: false,
            dry_run: false,
            isolated: false,
        }
    }
}

/// Load config (Tauri-aligned), build Brain + RunManager + shared subsystems.
pub async fn bootstrap_runtime(opts: BootstrapOptions) -> anyhow::Result<CliState> {
    let path_ref = opts.config_path.as_deref();
    let (mut config, loaded_path) = load_or_init_default(path_ref)?;
    eprintln!("Config: {}", loaded_path.display());

    if let Some(mode) = opts.permission {
        config.permissions.mode = mode;
    }

    if opts.isolated {
        apply_isolated_overrides(&mut config);
    }

    let mut brain = Brain::from_config(config)?;
    brain.set_tool_execution_mode(opts.tool_mode);

    if let Some(ref model) = opts.model {
        brain.switch_model(model)?;
    }

    if opts.dry_run || opts.enable_hooks {
        let mut hooks = brain.hook_registry().lock();
        if opts.dry_run {
            hooks.register(Box::new(crate::dry_run::DryRunHook));
        }
        if opts.enable_hooks {
            hooks.register(Box::new(agent_core::hooks::LoggingHook));
        }
    }

    let skill_manager = brain
        .skill_manager()
        .cloned()
        .expect("Brain always initializes a SkillManager");

    let session_db_path = agent_core::paths::get_memory_db_path();
    let session_db = session_db_path.to_string_lossy();
    let session_storage =
        agent_core::memory::storage::Storage::new(&session_db).expect("Failed to open session DB");
    let session_mgr = Arc::new(SessionManager::new(session_storage.clone()));

    let run_manager = RunManager::new(brain).with_session_manager(session_mgr.clone());

    let todo_list: Arc<Mutex<TodoList>> = Arc::new(Mutex::new(TodoList::new()));
    let task_board: Arc<Mutex<TaskBoard>> = Arc::new(Mutex::new(TaskBoard::new()));

    {
        let brain = run_manager.brain().clone();
        let tb = task_board.clone();
        let mc = brain.current_model_config().ok();
        let pc = brain.permissions().clone();
        // Todo tools are registered per-Run via Brain::build_tool_registry_for
        // (SessionPlanStore). Only extra task tools are injected here.
        brain.register_tool_fn_ctx(Box::new(move |reg, extra| {
            tasks::register_task_tools(
                reg,
                tb.clone(),
                mc.clone().unwrap_or_default(),
                pc.clone(),
                extra,
            );
        }));
    }

    let mcp_mgr = if opts.isolated {
        Arc::new(tokio::sync::Mutex::new(McpClientManager::from_config(
            run_manager.mcp_config(),
        )))
    } else {
        let mut mgr = McpClientManager::from_config(run_manager.mcp_config());
        let errors = mgr.connect_all().await;
        for (name, errs) in &errors {
            for err in errs {
                eprintln!("[MCP] Server '{}' connection failed: {}", name, err);
            }
        }
        if mgr.tool_count() > 0 {
            eprintln!(
                "[MCP] {} tools from {} servers",
                mgr.tool_count(),
                mgr.connected_servers().len()
            );
            let tool_defs = mgr.all_tools();
            let mgr_arc = Arc::new(tokio::sync::Mutex::new(mgr));
            {
                let mut reg = run_manager.brain().display_registry();
                agent_core::McpTool::register_all(&mut reg, mgr_arc.clone());
            }
            let mgr_arc2 = mgr_arc.clone();
            run_manager.brain().register_tool_fn(Box::new(move |reg: &mut agent_core::ToolRegistry| {
                agent_core::McpTool::register_all(reg, mgr_arc2.clone());
                for def in &tool_defs {
                    let qname = format!("mcp__{}__{}", def.server, def.name);
                    if !reg.has(&qname) {
                        reg.register(Box::new(agent_core::McpTool::new(
                            def.server.clone(),
                            def.name.clone(),
                            def.description.clone(),
                            def.parameters.clone(),
                            mgr_arc2.clone(),
                        )));
                    }
                }
            }));
            mgr_arc
        } else {
            Arc::new(tokio::sync::Mutex::new(mgr))
        }
    };

    let custom_agent_runner = Arc::new(agent_core::agent_registry::CustomAgentRunner::new(
        session_storage.clone(),
        run_manager.brain().clone(),
        session_mgr.clone(),
    ));
    let workflow_activities = agent_core::workflow::runtime::ActivityRegistry::new([Arc::new(
        agent_core::workflow::runtime::CustomAgentActivityAdapter::new(custom_agent_runner),
    )
        as Arc<dyn agent_core::workflow::runtime::ActivityAdapter>])?;
    let workflow_store = Arc::new(agent_core::workflow::runtime::SqliteWorkflowStore::new(
        session_storage.clone(),
    )?);
    let workflow_runtime = Arc::new(agent_core::workflow::runtime::DurableWorkflowRuntime::new(
        workflow_store.clone(),
        workflow_activities,
    ));
    let workflow_authoring = Arc::new(
        agent_core::workflow::runtime::WorkflowAuthoringService::new(
            session_storage,
            workflow_store,
        )?,
    );

    Ok(CliState {
        run_manager,
        context_history: Vec::new(),
        session_id: None,
        current_run_id: None,
        cancel_token: None,
        todo_list,
        task_board,
        skill_manager,
        mcp_mgr,
        session_mgr,
        workflow_runtime,
        workflow_authoring,
        pending_workflow_request: None,
    })
}

pub fn parse_permission_mode(s: &str) -> anyhow::Result<PermissionMode> {
    match s.to_lowercase().as_str() {
        "paranoid" => Ok(PermissionMode::Paranoid),
        "standard" => Ok(PermissionMode::Standard),
        "developer" => Ok(PermissionMode::Developer),
        "permissive" => Ok(PermissionMode::Permissive),
        "yolo" => Ok(PermissionMode::Yolo),
        other => anyhow::bail!(
            "invalid permission mode '{other}'. Use: paranoid|standard|developer|permissive|yolo"
        ),
    }
}

pub fn parse_tool_mode(s: &str) -> anyhow::Result<ToolExecutionMode> {
    match s.to_lowercase().as_str() {
        "parallel" | "par" => Ok(ToolExecutionMode::Parallel),
        "sequential" | "seq" => Ok(ToolExecutionMode::Sequential),
        other => anyhow::bail!("invalid tool mode '{other}'. Use: parallel|sequential"),
    }
}

pub fn resolve_config_path(override_path: Option<&str>) -> Option<std::path::PathBuf> {
    override_path.map(|p| Path::new(p).to_path_buf())
}

fn apply_isolated_overrides(config: &mut agent_core::Config) {
    let mem = config.memory.get_or_insert_with(Default::default);
    mem.mode = agent_core::MemoryMode::Stateless.as_str().to_string();
    mem.embedding_enabled = false;
    config.reflector_enabled = false;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_overrides_force_stateless_and_disable_reflector() {
        let mut cfg = agent_core::Config {
            default_model: "eval/mock".into(),
            providers: Default::default(),
            legacy_models: Default::default(),
            models: Default::default(),
            memory: None,
            permissions: Default::default(),
            mcp: Default::default(),
            reflector_enabled: true,
            btw_model: None,
            learn_model: None,
            coordinator_model: None,
            max_run_tokens: None,
        };
        apply_isolated_overrides(&mut cfg);
        let mem = cfg.memory.as_ref().expect("memory config populated");
        assert_eq!(mem.mode, "stateless");
        assert!(!mem.embedding_enabled);
        assert!(!cfg.reflector_enabled);
    }
}
