mod agent_conversation_runtime;
mod channel_commands;
mod commands_cron;
mod commands_files;
mod commands_memory;
mod commands_messaging;
mod commands_sessions;
mod commands_settings;
mod commands_skills;
mod commands_workflow;
mod cron_executor;
mod logging;
mod preview;
mod state;

use agent_core::{Brain, McpClientManager, McpTool, RunManager};
use parking_lot::Mutex;
use std::sync::Arc;
use tauri::{Emitter, Manager};
use tokio::sync::Mutex as AsyncMutex;

use commands_messaging::DesktopAgentMessageExecutor;
use logging::RotatingLogWriter;
use state::AppState;

pub(crate) use commands_messaging::{to_frontend_session, FrontendSession};

pub fn run() {
    // ── Initialize structured logging to ~/.agverse/logs/ ─────────
    // All `tracing::info!` / `debug!` / `warn!` / `error!` calls from
    // the Rust backend (including agent_core) are written here with 10 MB
    // size rotation (max 20 MB total).
    {
        let log_dir = agent_core::paths::get_agverse_dir().join("logs");
        let _ = std::fs::create_dir_all(&log_dir);
        let log_path = log_dir.join("agent.log");
        if let Ok(writer) = RotatingLogWriter::open(log_path) {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(
                    tracing_subscriber::EnvFilter::builder()
                        .from_env_lossy()
                        .add_directive("agent_core=info".parse().unwrap_or_default()),
                )
                .with_writer(std::sync::Mutex::new(writer))
                .try_init();
        }
    }

    tauri::Builder::default()        .setup(|app| {
            // Load config the same way as the CLI (`~/.agverse/config.toml`).
            let (config, config_path) = agent_core::load_or_init_default(None)
                .expect("Failed to load or init ~/.agverse/config.toml");
            let config_path_str = config_path.to_string_lossy().into_owned();

            // Build the Brain (reusable across all Runs) and bind config path for rule persistence
            let brain = Brain::from_config(config)
                .expect("Failed to build brain from config");
            brain.set_config_path(config_path);

            // Determine the SQLite path for project/session storage
            let db_path = if let Some(ref mem_config) = brain.config().memory {
                mem_config.db_path.clone()
            } else {
                agent_core::paths::get_memory_db_path().to_string_lossy().into_owned()
            };
            let storage = agent_core::memory::storage::Storage::new(&db_path)
                .expect("Failed to open storage database");
            let project_manager = Arc::new(Mutex::new(
                agent_core::ProjectManager::new(storage.clone())
            ));

            // Seed the default container project and migrate legacy sessions.
            // Use `~/.agverse/sessions` as the canonical path for `__adhoc_chat__`
            // (never startup `current_dir()`, which could point to `/` or a repo).
            {
                let db = storage.conn();
                let now = chrono::Utc::now().to_rfc3339();
                let sessions_root = agent_core::paths::get_agverse_dir().join("sessions");
                let _ = std::fs::create_dir_all(&sessions_root);
                let path = sessions_root.to_string_lossy().to_string();
                let _ = db.execute(
                    "INSERT OR IGNORE INTO projects (id, name, path, created_at, updated_at) VALUES ('__adhoc_chat__', 'Default', ?1, ?2, ?2)",
                    agent_core::rusqlite::params![&path, &now],
                );
                let _ = db.execute(
                    "UPDATE projects SET path = ?1 WHERE id = '__adhoc_chat__' AND path != ?1",
                    agent_core::rusqlite::params![&path],
                );
                let _ = db.execute(
                    "UPDATE sessions SET project_id = '__adhoc_chat__' WHERE project_id IS NULL OR project_id = ''",
                    [],
                );
            }

            // ── Startup zombie repair ─────────────────────────────────
            // If the app crashed / was killed / lost power, any prompt
            // still in 'running' state is an orphan. Mark them as
            // 'interrupted' so the frontend doesn't show "Working..."
            // forever. The ended_at timestamp uses the last saved message
            // time (most accurate), falling back to started_at, then now.
            // Same for workflow runs.
            {
                let db = storage.conn();
                let now = chrono::Utc::now().to_rfc3339();

                let zombie_prompts = db.execute(
                    "UPDATE prompts SET status = 'interrupted', ended_at = COALESCE( \
                     (SELECT sm.created_at FROM session_messages sm \
                      WHERE sm.session_id = prompts.session_id \
                      ORDER BY sm.msg_index DESC LIMIT 1), \
                     prompts.started_at, ?1) \
                     WHERE status = 'running'",
                    agent_core::rusqlite::params![now],
                ).unwrap_or(0);

                let zombie_workflows = db.execute(
                    "UPDATE workflow_runs SET status = 'interrupted', finished_at = ?1, error = 'App restarted — run was interrupted' WHERE status = 'running'",
                    agent_core::rusqlite::params![now],
                ).unwrap_or(0);

                if zombie_prompts > 0 || zombie_workflows > 0 {
                    eprintln!(
                        "[startup] zombie repair: {} prompts, {} workflow runs interrupted",
                        zombie_prompts, zombie_workflows
                    );
                }
            }

            let session_manager = Arc::new(
                agent_core::SessionManager::new(storage.clone())
            );

            // Shared workspace lease manager protecting concurrent Direct chats
            // and Channels targeting the same canonical project directory.
            let workspace_leases = agent_core::WorkspaceLeaseManager::new();

            // Build the RunManager — prompt lifecycle is owned here so CLI and
            // Tauri share the same prompts-table source of truth.
            let run_manager = RunManager::new(brain)
                .with_session_manager(session_manager.clone())
                .with_workspace_leases(workspace_leases.clone());

            // ── MCP: connect to configured servers and register tools ─
            // Tool definitions live in a parking_lot RwLock so the
            // per-Run registration callback (which runs synchronously
            // inside build_tool_registry) can always read them without
            // racing against the async connect_all task.
            let mcp_config = run_manager.mcp_config().clone();
            let mcp_tool_defs: Arc<parking_lot::RwLock<Vec<agent_core::McpToolDef>>> =
                Arc::new(parking_lot::RwLock::new(Vec::new()));
            let mcp_manager = Arc::new(AsyncMutex::new(
                McpClientManager::from_config(&mcp_config),
            ));

            // Initial connect + populate defs (runs async, does not block setup).
            {
                let mgr = mcp_manager.clone();
                let defs = mcp_tool_defs.clone();
                tauri::async_runtime::spawn(async move {
                    let mut g = mgr.lock().await;
                    let errors = g.connect_all().await;
                    for (name, errs) in &errors {
                        for err in errs {
                            eprintln!("[MCP] Server '{}' connection failed: {}", name, err);
                        }
                    }
                    let count = g.tool_count();
                    *defs.write() = g.all_tools();
                    if count > 0 {
                        eprintln!(
                            "[MCP] {} tools from {} servers",
                            count,
                            g.connected_servers().len()
                        );
                    }
                });
            }

            // Per-Run callback: reads the tool-defs snapshot (always succeeds,
            // no try_lock) and registers McpTool wrappers into the fresh
            // ToolRegistry for this Run.
            {
                let defs = mcp_tool_defs.clone();
                let mgr = mcp_manager.clone();
                run_manager
                    .brain()
                    .register_tool_fn(Box::new(move |registry| {
                        for tool_def in defs.read().iter() {
                            let t = McpTool::new(
                                tool_def.server.clone(),
                                tool_def.name.clone(),
                                tool_def.description.clone(),
                                tool_def.parameters.clone(),
                                mgr.clone(),
                            );
                            registry.register(Box::new(t));
                        }
                    }));
            }

            let preview_manager = preview::create_manager();

            // Per-Run callback: register the localhost preview agent tool.
            {
                let pm = preview_manager.clone();
                let proj = project_manager.clone();
                run_manager.brain().register_tool_fn(Box::new(move |registry| {
                    registry.register(Box::new(preview::tool::PreviewTool::new(
                        pm.clone(),
                        proj.clone(),
                    )));
                }));
            }

            // Grab handles BEFORE run_manager is moved into AppState —
            // used for deferred background warmup and index building below.
            let embed_model = run_manager
                .brain()
                .memory()
                .and_then(|mm| mm.lock().recall().embedding_model().cloned());
            let memory_mgr = run_manager.brain().memory().cloned();
            let reflection_daemon = run_manager.brain().reflection_daemon();

            let custom_agent_runner = Arc::new(
                agent_core::agent_registry::CustomAgentRunner::new(
                    storage.clone(),
                    run_manager.brain().clone(),
                    session_manager.clone(),
                ),
            );
            let agent_messaging = agent_core::AgentMessaging::new(storage.clone());
            let active_agent_runs = agent_core::ActiveAgentRuns::new();
            let agent_conversation_runtime =
                agent_conversation_runtime::AgentConversationRuntime::default();
            let swarm_coordinator = agent_core::SwarmCoordinator::new(
                storage.clone(),
                agent_messaging.clone(),
                active_agent_runs.clone(),
            );
            if let Err(error) = agent_messaging
                .recover_interrupted("application restarted during agent execution")
            {
                eprintln!("[agent-messaging] recovery failed: {error}");
            }
            if let Err(error) = swarm_coordinator
                .recover_interrupted("application restarted during agent execution")
            {
                eprintln!("[agent-swarm] recovery failed: {error}");
            }
            let agent_dispatcher = Arc::new(agent_core::AgentInboxDispatcher::new(
                agent_messaging.clone(),
                Arc::new(DesktopAgentMessageExecutor {
                    storage: storage.clone(),
                    runner: custom_agent_runner.clone(),
                    session_manager: session_manager.clone(),
                    base_permissions: run_manager.brain().config().permissions.clone(),
                    swarm_coordinator: swarm_coordinator.clone(),
                    agent_conversation_runtime: agent_conversation_runtime.clone(),
                    app_handle: app.handle().clone(),
                }),
                active_agent_runs.clone(),
                format!("desktop-{}", uuid::Uuid::new_v4()),
            )
            .with_swarm(swarm_coordinator.clone()));
            let workflow_approval_resolver = agent_core::runtime::ApprovalResolver::new();
            let workflow_stream_app = app.handle().clone();
            let workflow_state_app = app.handle().clone();
            // Coalesce high-frequency LLM token chunks on the Rust side (32ms cadence)
            // so parallel agent streams never flood WKWebView with hundreds of IPC calls/sec.
            let (workflow_stream_tx, mut workflow_stream_rx) =
                tokio::sync::mpsc::unbounded_channel::<
                    agent_core::workflow::runtime::WorkflowNodeStreamEvent,
                >();
            tauri::async_runtime::spawn(async move {
                let mut pending: Vec<agent_core::workflow::runtime::WorkflowNodeStreamEvent> =
                    Vec::new();
                let mut tick =
                    tokio::time::interval(std::time::Duration::from_millis(32));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    tokio::select! {
                        maybe_evt = workflow_stream_rx.recv() => {
                            let Some(evt) = maybe_evt else {
                                if !pending.is_empty() {
                                    let _ = workflow_stream_app.emit("workflow-stream-batch", &pending);
                                }
                                break;
                            };
                            const MAX_WORKFLOW_COALESCE_BYTES: usize = 16 * 1024;
                            let urgent = evt.kind == "approval_required";
                            let coalesceable = evt.kind == "text" || evt.kind == "thinking";
                            let mut coalesced = false;
                            let mut coalesced_len = 0usize;
                            if coalesceable {
                                // Only coalesce with the MOST RECENT buffered event for this
                                // (run_id, node_key, attempt) — never jump backwards over a
                                // tool_start/tool_end/turn_start boundary.
                                if let Some(last_for_node) = pending.iter_mut().rev().find(|prev| {
                                    prev.run_id == evt.run_id
                                        && prev.node_key == evt.node_key
                                        && prev.attempt == evt.attempt
                                }) {
                                    if last_for_node.kind == evt.kind {
                                        last_for_node.content.push_str(&evt.content);
                                        coalesced_len = last_for_node.content.len();
                                        coalesced = true;
                                    }
                                }
                            }
                            if !coalesced {
                                coalesced_len = evt.content.len();
                                pending.push(evt);
                            }
                            if (urgent || coalesced_len >= MAX_WORKFLOW_COALESCE_BYTES)
                                && !pending.is_empty()
                            {
                                let batch = std::mem::take(&mut pending);
                                let _ = workflow_stream_app.emit("workflow-stream-batch", &batch);
                            }
                        }
                        _ = tick.tick() => {
                            if !pending.is_empty() {
                                let batch = std::mem::take(&mut pending);
                                let _ = workflow_stream_app.emit("workflow-stream-batch", &batch);
                            }
                        }
                    }
                }
            });
            let workflow_activities =
                agent_core::workflow::runtime::ActivityRegistry::new([Arc::new(
                    agent_core::workflow::runtime::CustomAgentActivityAdapter::new(
                        custom_agent_runner,
                    )
                    .with_interactive_approval_resolver(workflow_approval_resolver.clone())
                    .with_stream_listener(Arc::new(move |event| {
                        let _ = workflow_stream_tx.send(event);
                    })),
                )
                    as Arc<dyn agent_core::workflow::runtime::ActivityAdapter>])
                .expect("Failed to build workflow activity registry");
            let workflow_store = Arc::new(
                agent_core::workflow::runtime::SqliteWorkflowStore::new(storage.clone())
                    .expect("Failed to initialize durable workflow storage"),
            );
            let workflow_runtime = Arc::new(
                agent_core::workflow::runtime::DurableWorkflowRuntime::new_with_listener(
                    workflow_store.clone(),
                    workflow_activities,
                    Some(Arc::new(move |snapshot, _events| {
                        let _ = workflow_state_app.emit(
                            "workflow-state-event",
                            serde_json::json!({
                                "snapshot": snapshot,
                            }),
                        );
                    })),
                ),
            );
            let workflow_authoring = Arc::new(
                agent_core::workflow::runtime::WorkflowAuthoringService::new(
                    storage.clone(),
                    workflow_store,
                )
                .expect("Failed to initialize workflow authoring storage"),
            );
            {
                let migrate_authoring = workflow_authoring.clone();
                let migrate_perms = run_manager.brain().config().permissions.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    if let Err(error) = migrate_authoring.migrate_legacy_workflows_once(&migrate_perms) {
                        eprintln!("[workflow] legacy migration warning: {error}");
                    }
                });
            }
            let agent_mentions_enabled = std::env::var("AGENT_CORE_AGENT_MENTIONS")
                .map(|value| !matches!(value.as_str(), "0" | "false" | "off"))
                .unwrap_or(true);

            let brain_snapshot =
                Arc::new(parking_lot::RwLock::new(run_manager.brain().clone()));
            let run_manager = Arc::new(AsyncMutex::new(run_manager));
            // Deterministic Lead-first / explicit-Roundtable routing (no hidden LLM classifier).
            let channel_room = agent_core::ChannelRoom::new(
                storage.clone(),
                Arc::new(channel_commands::AppDriveExecutor {
                    app: app.handle().clone(),
                }),
            );
            let recovered_room = channel_room.clone();
            let recovered_app = app.handle().clone();
            tauri::async_runtime::spawn_blocking(move || {
                match recovered_room.recover_interrupted() {
                    Ok(_) => {
                        let _ = recovered_app.emit(
                            "channel-list-updated",
                            serde_json::json!({ "recovered": true }),
                        );
                    }
                    Err(error) => {
                        eprintln!("[channel] recover interrupted failed: {error}");
                    }
                }
            });

            let cron_executor = Arc::new(cron_executor::DesktopCronExecutor {
                app_handle: app.handle().clone(),
                brain_snapshot: brain_snapshot.clone(),
                project_manager: project_manager.clone(),
                session_manager: session_manager.clone(),
                storage: storage.clone(),
                workflow_runtime: workflow_runtime.clone(),
                workflow_authoring: workflow_authoring.clone(),
                workspace_leases: workspace_leases.clone(),
            });
            let cron_event_app = app.handle().clone();
            let cron_engine = agent_core::CronEngine::new(
                storage.clone(),
                cron_executor,
                Some(Arc::new(move |ev| {
                    let _ = cron_event_app.emit("cronjob-event", &ev);
                })),
            )
            .expect("Failed to initialize scheduled task engine");

            app.manage(AppState {
                run_manager,
                brain_snapshot,
                config_path: config_path_str,
                project_manager,
                session_manager,
                storage: storage.clone(),
                agent_registry: agent_core::agent_registry::AgentRegistry::new(storage.clone()),
                agent_messaging,
                swarm_coordinator,
                agent_dispatcher: agent_dispatcher.clone(),
                active_agent_runs,
                channel_room,
                channel_workspace_leases: workspace_leases,
                agent_conversation_runtime,
                workflow_runtime: workflow_runtime.clone(),
                workflow_authoring,
                workflow_approval_resolver,
                agent_mentions_enabled,
                mcp_manager,
                mcp_tool_defs,
                preview_manager,
                cron_engine: cron_engine.clone(),
            });

            {
                let cron_for_start = cron_engine.clone();
                tauri::async_runtime::spawn(async move {
                    cron_for_start.start();
                });
            }

            tauri::async_runtime::spawn(async move {
                if let Err(error) =
                    agent_core::workflow::runtime::WorkflowRuntime::recover(
                        workflow_runtime.as_ref(),
                    )
                    .await
                {
                    eprintln!("[workflow] recovery failed: {error}");
                }
            });

            tauri::async_runtime::spawn(async move {
                agent_dispatcher.run().await;
            });

            if let Some(daemon) = reflection_daemon {
                tauri::async_runtime::spawn(async move {
                    daemon.start();
                });
            }

            let preview_mgr = {
                let state = app.state::<AppState>();
                state.preview_manager.clone()
            };
            let app_handle = app.handle().clone();
            tauri::async_runtime::block_on(async {
                preview_mgr.set_app_handle(app_handle).await;
            });

            // Periodic lightweight SQLite maintenance (PRAGMA optimize,
            // incremental_vacuum, WAL truncate) so freelist pages and WAL size
            // stay bounded even when Memory is disabled or Stateless.
            {
                let maintain_storage = storage.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                    let mut interval =
                        tokio::time::interval(std::time::Duration::from_secs(30 * 60));
                    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    loop {
                        interval.tick().await;
                        let s = maintain_storage.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            if let Err(e) = s.maintain() {
                                eprintln!("[sqlite] periodic maintain skipped: {e}");
                            }
                        })
                        .await;
                    }
                });
            }

            // Deferred warmup: wait for the UI to render, then preload the
            // embedding model so the first real embed() call doesn't stall.
            if let Some(model) = embed_model {
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                    eprintln!("[warmup] preloading embedding model...");
                    match tokio::task::spawn_blocking(move || {
                        model.embed_single("warmup")
                    }).await {
                        Ok(Ok(_)) => eprintln!("[warmup] embedding model ready"),
                        Ok(Err(e)) => eprintln!("[warmup] failed: {e}"),
                        Err(e) => eprintln!("[warmup] task panicked: {e}"),
                    }
                });
            }

            // Deferred index building: build BM25 + HNSW in background so
            // the UI isn't blocked. Searches fall back to SQLite until done.
            //
            // We clone the Storage handle (brief lock) so the CPU-heavy build
            // runs on a dedicated OS thread WITHOUT holding the MemoryManager
            // lock — UI operations like chat / search / memory store can
            // proceed concurrently.
            if let Some(mm) = memory_mgr {
                let storage = mm.lock().recall().storage();
                // mm (Arc) is kept alive and moved into the thread below
                std::thread::Builder::new()
                    .name("index-builder".into())
                    .spawn(move || {
                        eprintln!("[index] building search indexes (BM25 + HNSW)...");
                        let start = std::time::Instant::now();
                        let bm25 = agent_core::memory::MemoryManager::build_bm25_from(&storage).ok();
                        let hnsw = agent_core::memory::MemoryManager::build_hnsw_from(&storage).ok();
                        eprintln!("[index] BM25 + HNSW ready in {:?}", start.elapsed());

                        // Brief lock to inject built indexes
                        let mut mm = mm.lock();
                        if let Some(b) = bm25 { mm.set_bm25(b); }
                        if let Some(h) = hnsw { mm.set_hnsw(h); }
                    })
                    .expect("failed to spawn index builder thread");
            }

            Ok(())
        })
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            commands_messaging::send_message, commands_messaging::approve_tool, commands_messaging::approve_agent_conversation_tool, commands_messaging::answer_input,
            commands_messaging::clear_session_goal, commands_messaging::abort_agent, commands_messaging::replay_since,
            commands_sessions::get_session_plans, commands_sessions::resume_session_plan, commands_sessions::cancel_session_plan, commands_sessions::clear_session_plans,
            commands_messaging::btw_query,
            commands_messaging::pause_run, commands_messaging::resume_run, commands_messaging::steer_run, commands_messaging::cancel_steer, commands_sessions::get_run_state,
            commands_files::list_directory, commands_files::search_files,
            commands_settings::get_config, commands_settings::save_config, commands_settings::switch_model,
            commands_settings::list_provider_presets, commands_settings::discover_provider_models, commands_settings::test_provider_connection,
            commands_settings::resolve_all_model_capabilities, commands_settings::patch_model_settings, commands_settings::set_permission_level,
            commands_settings::get_permission_governance, commands_settings::update_permission_settings,
            commands_settings::remove_permission_whitelist, commands_settings::add_permission_blacklist,
            commands_settings::remove_permission_blacklist, commands_settings::clear_session_permissions,
            commands_sessions::get_context_usage, commands_sessions::compact_session_context, commands_settings::set_mode, commands_settings::get_mode,
            commands_sessions::create_session, commands_sessions::delete_session, commands_sessions::rename_session,
            commands_sessions::list_session_artifacts, commands_sessions::read_session_file,
            commands_sessions::get_session_workspace_changes, commands_sessions::apply_session_changes_back,
            commands_sessions::retry_session_from_prompt, commands_sessions::resume_session,
            commands_files::list_projects, commands_files::create_project, commands_files::create_new_project, commands_files::get_documents_dir, commands_files::get_default_project_path,
            commands_files::set_project_pinned, commands_files::set_session_pinned,
            commands_files::delete_project, commands_files::rename_project, commands_files::open_in_explorer,
            commands_files::resolve_page_image,
            commands_files::list_git_branches, commands_files::switch_git_branch, commands_files::get_project_sessions,
            commands_memory::get_agverse_md, commands_memory::clear_agverse_pending_notes, commands_memory::promote_agverse_pending_notes,
            commands_memory::maintain_agverse_md, commands_memory::reorganize_agverse_md, commands_memory::restore_previous_agverse_md, commands_memory::has_agverse_md_backup,
            commands_memory::get_reflection_status, commands_memory::trigger_reflection_now, commands_memory::skip_reflection_backlog,
            commands_memory::get_memory_changes, commands_memory::undo_memory_change, commands_memory::resolve_pinned_conflict, commands_memory::list_durable_facts, commands_memory::toggle_fact_pin,
            commands_files::read_file, commands_files::read_attachment_data_url, commands_skills::get_skills, commands_skills::invalidate_skills_cache,
            commands_cron::list_cronjobs, commands_cron::get_cron_dashboard, commands_cron::preview_cron_schedule,
            commands_cron::create_cronjob, commands_cron::update_cronjob, commands_cron::delete_cronjob, commands_cron::toggle_cronjob,
            commands_cron::duplicate_cronjob, commands_cron::run_cronjob_now, commands_cron::cancel_cronjob_run, commands_cron::list_cronjob_runs,
            commands_cron::open_cronjob_chat,
            channel_commands::list_available_tools,
            channel_commands::create_agent, channel_commands::list_agents, channel_commands::get_agent,
            channel_commands::update_agent, channel_commands::delete_agent,
            channel_commands::search_agent_memory, channel_commands::get_agent_history,
            channel_commands::run_agent_standalone,
            channel_commands::open_agent_conversation, channel_commands::list_agent_conversations,
            channel_commands::send_agent_conversation_message,
            channel_commands::stop_channel_run, channel_commands::retry_channel_turn,
            channel_commands::mark_channel_read,
            channel_commands::create_agent_channel, channel_commands::create_direct_channel,
            channel_commands::list_channels, channel_commands::add_channel_member,
            channel_commands::remove_channel_member, channel_commands::set_channel_lead,
            channel_commands::update_agent_channel,
            channel_commands::list_channel_artifacts, channel_commands::delete_channel_artifact,
            channel_commands::import_channel_paths, channel_commands::apply_channel_back,
            channel_commands::get_channel_room_board, channel_commands::get_channel_workspace_mode,
            channel_commands::set_channel_workspace_mode,
            channel_commands::set_channel_collaboration_mode,
            channel_commands::get_agent_persona_memory, channel_commands::save_agent_persona_memory,
            channel_commands::restore_agent_persona_memory_backup,
            channel_commands::reorganize_agent_persona_memory,
            channel_commands::delete_agent_memory_entry,
            channel_commands::clear_agent_legacy_memories,
            channel_commands::open_agent_channel,
            channel_commands::observe_agent_swarm, channel_commands::command_agent_swarm,
            commands_workflow::validate_workflow,
            commands_workflow::create_studio_workflow, commands_workflow::save_studio_workflow, commands_workflow::validate_studio_workflow,
            commands_workflow::rename_studio_workflow, commands_workflow::duplicate_studio_workflow, commands_workflow::run_studio_workflow,
            commands_workflow::send_workflow_signal, commands_workflow::pause_workflow_run, commands_workflow::resume_workflow_run,
            commands_workflow::resolve_workflow_tool_approval,
            commands_workflow::list_workflow_library, commands_workflow::get_workflow_library_entry,
            commands_workflow::list_workflow_revision_history, commands_workflow::list_runtime_workflow_runs,
            commands_workflow::save_workflow_library_draft, commands_workflow::publish_workflow_revision,
            commands_workflow::delete_workflow_library_entry, commands_workflow::run_published_workflow,
            commands_workflow::publish_legacy_workflow_for_chat,
            commands_workflow::create_workflow, commands_workflow::list_workflows, commands_workflow::get_workflow, commands_workflow::save_workflow, commands_workflow::delete_workflow,
            commands_workflow::run_workflow, commands_workflow::cancel_workflow_run, commands_workflow::observe_workflow_run, commands_workflow::list_workflow_runs,
            commands_workflow::list_canvas_workflow_runs, commands_workflow::get_workflow_run_results,
            commands_skills::generate_agent_skill_drafts, commands_skills::list_skill_drafts, commands_skills::approve_skill_draft, commands_skills::reject_skill_draft,
            preview::preview_start, preview::preview_stop, preview::preview_restart,
            preview::preview_get, preview::preview_list, preview::preview_set_visibility,
            preview::preview_open_popout, preview::preview_close_popout, preview::preview_logs,
            preview::preview_detect_framework
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                let state = app.state::<AppState>();
                let run_mgr = state.run_manager.clone();
                let mcp_mgr = state.mcp_manager.clone();
                let preview_mgr = state.preview_manager.clone();
                let cron_eng = state.cron_engine.clone();
                // 0. Stop the scheduled task engine and cancel any in-flight scheduled runs.
                cron_eng.shutdown();
                tauri::async_runtime::block_on(async {
                    // 1. Cancel all runs, kill supervised child process groups
                    //    (shell/script/REPL/subagents), and drop in-flight tool futures.
                    if let Ok(mgr) = tokio::time::timeout(
                        std::time::Duration::from_secs(2),
                        run_mgr.lock(),
                    )
                    .await
                    {
                        mgr.shutdown_all().await;
                    }
                    // 2. Shut down all MCP server process groups (npx/node/python/etc.).
                    if let Ok(mut mcp) = tokio::time::timeout(
                        std::time::Duration::from_secs(2),
                        mcp_mgr.lock(),
                    )
                    .await
                    {
                        let _ = mcp.shutdown_all().await;
                    }
                    // 3. Stop all localhost preview servers.
                    preview_mgr.shutdown_all().await;
                });
            }
        });
}
