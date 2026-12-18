use super::*;
use crate::types::{Message, ReasoningState, Role};
use chrono::Utc;
use std::sync::Arc;
use tempfile::TempDir;

fn make_manager() -> (SessionManager, TempDir) {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("test.db");
    let storage = crate::memory::storage::Storage::new(db_path.to_str().unwrap()).unwrap();
    (SessionManager::new(storage), dir)
}

fn make_messages() -> Vec<Message> {
    vec![
        Message {
            role: Role::User,
            content: Some("帮我修复权限系统的bug".to_string()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            model: None,
            metadata: None,
            reasoning: None,
            images: None,
        },
        Message {
            role: Role::Assistant,
            content: Some("let me check".to_string()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            model: None,
            metadata: None,
            reasoning: None,
            images: None,
        },
        Message {
            role: Role::Assistant,
            content: None,
            tool_calls: Some(vec![crate::types::ToolCall {
                id: "call_1".to_string(),
                call_type: "function".to_string(),
                function: crate::types::FunctionCall {
                    name: "read_file".to_string(),
                    arguments: r#"{"path":"src/permission/mod.rs"}"#.to_string(),
                },
            }]),
            tool_call_id: None,
            name: None,
            model: None,
            metadata: None,
            reasoning: None,
            images: None,
        },
        Message {
            role: Role::Tool,
            content: Some("pub struct PermissionPolicy {...}".to_string()),
            tool_calls: None,
            tool_call_id: Some("call_1".to_string()),
            name: Some("read_file".to_string()),
            model: None,
            metadata: None,
            reasoning: None,
            images: None,
        },
    ]
}

#[test]
fn test_save_and_list() {
    let (mgr, _dir) = make_manager();
    let msgs = make_messages();
    let id = mgr.save(None, &msgs, "/home/project", "gpt-4o").unwrap();
    assert!(!id.is_empty());

    let sessions = mgr.list(false).unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, id);
    assert_eq!(sessions[0].message_count, 4);
    assert_eq!(sessions[0].cwd, "/home/project");
    assert_eq!(sessions[0].model_used, "gpt-4o");
}

#[test]
fn canonical_transcript_round_trip_preserves_provider_order() {
    let (mgr, _dir) = make_manager();
    let mut messages = make_messages();
    messages.push(Message::assistant_with_tools(
        "second tool",
        vec![crate::types::ToolCall {
            id: "call_2".into(),
            call_type: "function".into(),
            function: crate::types::FunctionCall {
                name: "grep".into(),
                arguments: r#"{"pattern":"PermissionDecision"}"#.into(),
            },
        }],
    ));
    messages.push(Message::tool(
        "call_2".into(),
        "matches".into(),
        Some("grep".into()),
    ));
    messages.push(Message::assistant("final answer"));

    let session_id = mgr.save(None, &messages, "/tmp", "test-model").unwrap();
    mgr.save_canonical_transcript(&session_id, &messages)
        .unwrap();
    let resumed = mgr.resume(&session_id).unwrap().unwrap();

    assert_eq!(
        serde_json::to_value(&resumed.messages).unwrap(),
        serde_json::to_value(&messages).unwrap(),
    );
}

#[test]
fn subagent_session_persists_full_lineage() {
    let (mgr, _dir) = make_manager();
    let parent_id = mgr
        .save(None, &[Message::user("parent")], "/tmp", "m")
        .unwrap();
    let child_id = mgr
        .save_subagent_with_messages(
            "researcher",
            &[Message::user("child task"), Message::assistant("done")],
            Some(&parent_id),
            Some("parent-run"),
            Some("call-42"),
        )
        .unwrap();
    let lineage = mgr.subagent_lineage(&child_id).unwrap().unwrap();
    assert_eq!(lineage.parent_session_id, parent_id);
    assert_eq!(lineage.parent_run_id, "parent-run");
    assert_eq!(lineage.parent_call_id, "call-42");
    assert!(!lineage.child_run_id.is_empty());
}

#[test]
fn retry_rewind_truncates_canonical_messages_at_prompt_boundary() {
    let (mgr, _dir) = make_manager();
    let messages = vec![
        Message::user("one"),
        Message::assistant("answer one"),
        Message::user("two"),
        Message::assistant("answer two"),
    ];
    let session_id = mgr.save(None, &messages, "/tmp", "m").unwrap();
    let resumed = mgr.resume(&session_id).unwrap().unwrap();
    let second_prompt_id = resumed.prompts[1].id.clone();

    mgr.truncate_before_prompt(&session_id, &second_prompt_id)
        .unwrap();
    let rewound = mgr.resume(&session_id).unwrap().unwrap();
    assert_eq!(rewound.messages.len(), 2);
    assert_eq!(rewound.messages[0].content.as_deref(), Some("one"));
    assert_eq!(rewound.messages[1].content.as_deref(), Some("answer one"));
}

#[test]
fn save_for_prompt_keeps_precreated_prompt_id_as_rewind_key() {
    let (mgr, _dir) = make_manager();
    let session_id = mgr
        .save(
            None,
            &[Message::user("seed"), Message::assistant("ok")],
            "/tmp",
            "m",
        )
        .unwrap();
    let (prompt_id, turn) = mgr.create_prompt(&session_id, "m").unwrap();
    assert_eq!(turn, 1);

    let messages = vec![
        Message::user("seed"),
        Message::assistant("ok"),
        Message::user("weather?"),
    ];
    mgr.save_canonical_transcript_for_prompt(&session_id, &messages, &prompt_id)
        .unwrap();

    let resumed = mgr.resume(&session_id).unwrap().unwrap();
    assert_eq!(resumed.prompts.len(), 2);
    assert_eq!(resumed.prompts[1].id, prompt_id);
    assert_eq!(
        resumed.prompts[1].messages[0].content.as_deref(),
        Some("weather?")
    );

    // Rewind by the same id the frontend would hold after runIdSet.
    mgr.truncate_before_prompt(&session_id, &prompt_id).unwrap();
    let rewound = mgr.resume(&session_id).unwrap().unwrap();
    assert_eq!(rewound.messages.len(), 2);
    assert_eq!(rewound.messages[0].content.as_deref(), Some("seed"));
    assert!(!rewound.prompts.iter().any(|p| p.id == prompt_id));
}

#[test]
fn test_create_prompt_bumps_session_updated_at() {
    let (mgr, _dir) = make_manager();
    let msgs = vec![Message::user("hello")];
    let session_id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();
    let before = mgr.get_meta(&session_id).unwrap().unwrap().updated_at;

    std::thread::sleep(std::time::Duration::from_millis(5));
    let (_prompt_id, _turn) = mgr.create_prompt(&session_id, "gpt-4o").unwrap();
    let after = mgr.get_meta(&session_id).unwrap().unwrap().updated_at;

    assert_ne!(before, after);
    assert!(after >= before);
}

#[test]
fn test_auto_title_from_first_user_message() {
    let (mgr, _dir) = make_manager();
    let msgs = vec![
        Message::user("帮我修复权限系统的bug"),
        Message::assistant("好的"),
    ];
    let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();

    let meta = mgr.get_meta(&id).unwrap().unwrap();
    assert_eq!(meta.title, "帮我修复权限系统的bug");
}

#[test]
fn test_auto_title_untitled_when_no_user_msg() {
    let (mgr, _dir) = make_manager();
    let msgs = vec![
        Message::system("system prompt"),
        Message::assistant("hello"),
    ];
    let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();
    let meta = mgr.get_meta(&id).unwrap().unwrap();
    assert_eq!(meta.title, "Untitled");
}

#[test]
fn test_save_updates_existing() {
    let (mgr, _dir) = make_manager();

    // First save
    let msgs1 = vec![Message::user("hello")];
    let id = mgr.save(None, &msgs1, "/tmp", "gpt").unwrap();

    // Update with more messages
    let msgs2 = vec![Message::user("hello"), Message::assistant("hi there")];
    mgr.save(Some(&id), &msgs2, "/tmp", "gpt-4").unwrap();

    let meta = mgr.get_meta(&id).unwrap().unwrap();
    assert_eq!(meta.message_count, 2);
    assert_eq!(meta.model_used, "gpt-4");
}

#[test]
fn test_resume_loads_all_messages() {
    let (mgr, _dir) = make_manager();
    let msgs = make_messages();
    let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();

    let session = mgr.resume(&id).unwrap().unwrap();
    assert_eq!(session.messages.len(), 4);
    assert_eq!(session.messages[0].role, Role::User);
    assert_eq!(
        session.messages[0].content.as_deref().unwrap(),
        "帮我修复权限系统的bug"
    );
    assert_eq!(session.messages[1].role, Role::Assistant);

    // Tool call message
    let tc = session.messages[2].tool_calls.as_ref().unwrap();
    assert_eq!(tc[0].function.name, "read_file");

    // Tool result message
    assert_eq!(session.messages[3].role, Role::Tool);
    assert_eq!(
        session.messages[3].tool_call_id.as_deref().unwrap(),
        "call_1"
    );
    assert!(
        session.messages[3]
            .content
            .as_ref()
            .unwrap()
            .contains("PermissionPolicy")
    );
}

/// Dual-track: persisting the full transcript (not the compacted model
/// window) keeps older turns available on resume. A synthetic summary
/// that only exists in the model window must not land in SQLite.
#[test]
fn dual_track_persist_full_not_compacted_window() {
    let (mgr, _dir) = make_manager();

    let mut full = Vec::new();
    for i in 0..6 {
        full.push(Message::user(&format!("old user {i}")));
        full.push(Message::assistant(&format!("old assistant {i}")));
    }

    let id = mgr.save(None, &full, "/tmp", "gpt").unwrap();

    // Simulate what a compacted model window looks like (must never be
    // the canonical write after dual-track).
    let compacted_window = vec![
        Message::assistant(
            "[Compressed turns 1-4]\nDecisions made:\n  • keep going\nKey facts:\n  • fact",
        ),
        Message::user("old user 5"),
        Message::assistant("old assistant 5"),
    ];

    // Correct path: rewrite from full (as Run.refresh_context_snapshot now does).
    mgr.save_canonical_transcript(&id, &full).unwrap();
    let resumed = mgr.resume(&id).unwrap().unwrap();
    assert_eq!(resumed.messages.len(), full.len());
    assert_eq!(
        resumed.messages[0].content.as_deref(),
        Some("old user 0"),
        "oldest turns must survive resume"
    );
    assert!(
        !resumed.messages.iter().any(|m| {
            m.content
                .as_deref()
                .is_some_and(|c| c.contains("[Compressed turns"))
        }),
        "LLM summary must not appear in the persisted full transcript"
    );

    // Contrast: if we wrongly saved the model window, old turns vanish
    // and the summary leaks into UI resume.
    mgr.save_canonical_transcript(&id, &compacted_window)
        .unwrap();
    let wrong = mgr.resume(&id).unwrap().unwrap();
    assert_eq!(wrong.messages.len(), compacted_window.len());
    assert!(
        wrong.messages[0]
            .content
            .as_deref()
            .is_some_and(|c| c.contains("[Compressed turns")),
        "sanity: compacted window really would poison resume if persisted"
    );

    // Restore full again — resume recovers all turns (the dual-track contract).
    mgr.save_canonical_transcript(&id, &full).unwrap();
    let recovered = mgr.resume(&id).unwrap().unwrap();
    assert_eq!(recovered.messages.len(), full.len());
    assert_eq!(recovered.messages[0].content.as_deref(), Some("old user 0"));
}

#[test]
fn model_window_checkpoint_survives_next_run_and_merges_new_messages() {
    let (mgr, _dir) = make_manager();
    let full = vec![
        Message::user("old user"),
        Message::assistant("old assistant"),
        Message::user("recent user"),
        Message::assistant("recent assistant").with_reasoning(ReasoningState {
            text: Some("reasoning".into()),
            encrypted_content: Some("opaque-checkpoint".into()),
            signature: Some("signature".into()),
            summary: None,
        }),
    ];
    let id = mgr.save(None, &full, "/tmp", "model-a").unwrap();
    let compacted = full[2..].to_vec();

    mgr.save_model_window_checkpoint(&id, "model-a", &full, &compacted)
        .unwrap();
    mgr.save_canonical_transcript(&id, &full).unwrap();
    let persisted_full = mgr.resume(&id).unwrap().unwrap().messages;
    let initial = mgr
        .load_model_window_checkpoint(&id, &persisted_full, "model-a")
        .unwrap()
        .unwrap();
    assert_eq!(initial.len(), compacted.len());
    assert_eq!(
        initial[0].content.as_deref(),
        compacted[0].content.as_deref()
    );
    assert_eq!(
        initial[1]
            .reasoning
            .as_ref()
            .and_then(|reasoning| reasoning.encrypted_content.as_deref()),
        Some("opaque-checkpoint")
    );

    let mut extended = persisted_full;
    extended.push(Message::user("next run"));
    let restored = mgr
        .load_model_window_checkpoint(&id, &extended, "model-a")
        .unwrap()
        .unwrap();
    assert_eq!(restored.len(), compacted.len() + 1);
    assert_eq!(
        restored[0].content.as_deref(),
        compacted[0].content.as_deref()
    );
    assert_eq!(
        restored
            .last()
            .and_then(|message| message.content.as_deref()),
        Some("next run")
    );

    let mut rewritten = extended;
    rewritten[0] = Message::user("rewound branch");
    assert!(
        mgr.load_model_window_checkpoint(&id, &rewritten, "model-a")
            .unwrap()
            .is_none(),
        "a checkpoint from another transcript branch must not be reused"
    );
}

#[test]
fn model_switch_reuses_compacted_text_but_strips_provider_bound_reasoning() {
    let (mgr, _dir) = make_manager();
    let checkpoint_source = vec![
        Message::user("recent user"),
        Message::assistant("recent assistant").with_reasoning(ReasoningState {
            text: Some("private thinking".into()),
            encrypted_content: Some("provider-a-blob".into()),
            signature: Some("provider-a-signature".into()),
            summary: None,
        }),
    ];
    let id = mgr
        .save(None, &checkpoint_source, "/tmp", "model-a")
        .unwrap();
    mgr.save_model_window_checkpoint(&id, "model-a", &checkpoint_source, &checkpoint_source)
        .unwrap();
    let mut full = checkpoint_source;
    full.push(
        Message::assistant("suffix assistant").with_reasoning(ReasoningState {
            text: Some("suffix private thinking".into()),
            encrypted_content: Some("suffix-provider-a-blob".into()),
            signature: Some("suffix-provider-a-signature".into()),
            summary: None,
        }),
    );

    let restored = mgr
        .load_model_window_checkpoint(&id, &full, "model-b")
        .unwrap()
        .unwrap();

    assert_eq!(restored.len(), 3);
    assert_eq!(restored[1].content.as_deref(), Some("recent assistant"));
    assert!(
        restored[1..]
            .iter()
            .all(|message| message.reasoning.is_none()),
        "provider-bound reasoning in both the checkpoint and appended suffix must not cross a model switch"
    );
}

#[test]
fn snapshot_messages_preserve_opaque_reasoning_via_metadata() {
    let messages = vec![
        Message::assistant("working").with_reasoning(ReasoningState {
            text: Some("plain reasoning".into()),
            encrypted_content: Some("opaque-blob".into()),
            signature: Some("provider-signature".into()),
            summary: None,
        }),
    ];

    let snapshot = messages_for_snapshot(&messages);
    let json = serde_json::to_string(&snapshot).unwrap();
    assert!(json.contains(REASONING_METADATA_KEY));
    assert!(json.contains("opaque-blob"));

    let decoded: Vec<Message> = serde_json::from_str(&json).unwrap();
    let (metadata, reasoning) = split_reasoning_from_metadata(decoded[0].metadata.clone());
    assert!(metadata.is_none());
    let reasoning = reasoning.expect("reasoning must survive snapshot JSON");
    assert_eq!(reasoning.encrypted_content.as_deref(), Some("opaque-blob"));
    assert_eq!(reasoning.signature.as_deref(), Some("provider-signature"));
}

#[test]
fn interrupted_resume_keeps_complete_tool_pairs_and_drops_only_dangling_calls() {
    let (mgr, _dir) = make_manager();
    let mut msgs = make_messages();
    msgs.push(Message::assistant_with_tools(
        "unfinished",
        vec![crate::types::ToolCall {
            id: "call_dangling".to_string(),
            call_type: "function".to_string(),
            function: crate::types::FunctionCall {
                name: "shell".to_string(),
                arguments: "{}".to_string(),
            },
        }],
    ));
    let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();
    let first = mgr.resume(&id).unwrap().unwrap();
    let prompt_id = first.prompts[0].id.clone();
    mgr.finish_prompt(&prompt_id, "interrupted", &serde_json::json!({}))
        .unwrap();

    let resumed = mgr.resume(&id).unwrap().unwrap();
    assert!(
        resumed
            .messages
            .iter()
            .any(|m| m.role == Role::Tool && m.tool_call_id.as_deref() == Some("call_1"))
    );
    assert!(resumed.messages.iter().any(|m| {
        m.tool_calls
            .as_ref()
            .is_some_and(|calls| calls.iter().any(|call| call.id == "call_1"))
    }));
    assert!(!resumed.messages.iter().any(|m| {
        m.tool_calls
            .as_ref()
            .is_some_and(|calls| calls.iter().any(|call| call.id == "call_dangling"))
    }));
    assert!(!resumed.messages.iter().any(|m| {
        m.content
            .as_deref()
            .is_some_and(|content| content.contains("Execution Interrupted"))
    }));
}

#[test]
fn test_resume_nonexistent() {
    let (mgr, _dir) = make_manager();
    let result = mgr.resume("does-not-exist").unwrap();
    assert!(result.is_none());
}

#[test]
fn test_rename() {
    let (mgr, _dir) = make_manager();
    let msgs = vec![Message::user("hello")];
    let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();

    assert!(mgr.rename(&id, "My Important Session").unwrap());
    let meta = mgr.get_meta(&id).unwrap().unwrap();
    assert_eq!(meta.title, "My Important Session");
}

#[test]
fn test_rename_nonexistent() {
    let (mgr, _dir) = make_manager();
    assert!(!mgr.rename("nope", "whatever").unwrap());
}

#[test]
fn test_summary() {
    let (mgr, _dir) = make_manager();
    let msgs = vec![Message::user("hello")];
    let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();

    mgr.set_summary(&id, "User said hello and started a new project.")
        .unwrap();
    let meta = mgr.get_meta(&id).unwrap().unwrap();
    assert!(meta.summary.contains("hello"));
}

#[test]
fn test_tags() {
    let (mgr, _dir) = make_manager();
    let msgs = vec![Message::user("hello")];
    let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();

    mgr.add_tags(&id, &["rust", "permission"]).unwrap();
    mgr.add_tags(&id, &["rust", "refactor"]).unwrap(); // "rust" should not duplicate

    let meta = mgr.get_meta(&id).unwrap().unwrap();
    assert!(meta.tags.contains(&"rust".to_string()));
    assert!(meta.tags.contains(&"permission".to_string()));
    assert!(meta.tags.contains(&"refactor".to_string()));
    assert_eq!(meta.tags.len(), 3);
}

#[test]
fn test_archive_and_list() {
    let (mgr, _dir) = make_manager();

    let id1 = mgr
        .save(None, &[Message::user("a")], "/tmp", "gpt")
        .unwrap();
    let id2 = mgr
        .save(None, &[Message::user("b")], "/tmp", "gpt")
        .unwrap();

    mgr.archive(&id1).unwrap();

    // Default list skips archived
    let active = mgr.list(false).unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, id2);

    // Include archived
    let all = mgr.list(true).unwrap();
    assert_eq!(all.len(), 2);
}

#[test]
fn test_unarchive() {
    let (mgr, _dir) = make_manager();
    let id = mgr
        .save(None, &[Message::user("a")], "/tmp", "gpt")
        .unwrap();
    mgr.archive(&id).unwrap();
    assert_eq!(mgr.list(false).unwrap().len(), 0);

    mgr.unarchive(&id).unwrap();
    assert_eq!(mgr.list(false).unwrap().len(), 1);
}

#[test]
fn test_delete_removes_messages() {
    let (mgr, _dir) = make_manager();
    let msgs = make_messages();
    let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();

    mgr.delete(&id).unwrap();

    assert!(mgr.get_meta(&id).unwrap().is_none());
    assert!(mgr.resume(&id).unwrap().is_none());
}

#[test]
fn test_search_by_keyword() {
    let (mgr, _dir) = make_manager();

    mgr.save(None, &[Message::user("Rust内存管理问题")], "/tmp", "gpt")
        .unwrap();
    mgr.save(None, &[Message::user("Python脚本优化")], "/tmp", "gpt")
        .unwrap();
    mgr.save(None, &[Message::user("Docker部署Rust服务")], "/tmp", "gpt")
        .unwrap();

    mgr.set_summary(
        &mgr.list(false).unwrap()[0].id,
        "讨论了Rust的所有权和生命周期",
    )
    .unwrap();

    let results = mgr.search("Rust", 10).unwrap();
    assert_eq!(results.len(), 2);
}

#[test]
fn test_purge_archived() {
    let (mgr, _dir) = make_manager();

    let id1 = mgr
        .save(None, &[Message::user("a")], "/tmp", "gpt")
        .unwrap();
    mgr.save(None, &[Message::user("b")], "/tmp", "gpt")
        .unwrap();
    mgr.archive(&id1).unwrap();

    let deleted = mgr.purge_archived().unwrap();
    assert_eq!(deleted, 1);
    assert_eq!(mgr.list(true).unwrap().len(), 1); // only "b" remains
}

#[test]
fn test_count() {
    let (mgr, _dir) = make_manager();

    mgr.save(None, &[Message::user("a")], "/tmp", "gpt")
        .unwrap();
    let id2 = mgr
        .save(None, &[Message::user("b")], "/tmp", "gpt")
        .unwrap();
    mgr.archive(&id2).unwrap();

    let counts = mgr.count().unwrap();
    assert_eq!(counts.total, 2);
    assert_eq!(counts.active, 1);
    assert_eq!(counts.archived, 1);
}

#[test]
fn test_save_empty_messages() {
    let (mgr, _dir) = make_manager();
    let id = mgr.save(None, &[], "/tmp", "gpt").unwrap();
    let meta = mgr.get_meta(&id).unwrap().unwrap();
    assert_eq!(meta.message_count, 0);
    assert_eq!(meta.title, "Untitled");
}

#[test]
fn test_auto_title_truncates_long() {
    let (mgr, _dir) = make_manager();
    let long_msg = "a".repeat(200);
    let msgs = vec![Message::user(&long_msg)];
    let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();

    let meta = mgr.get_meta(&id).unwrap().unwrap();
    assert!(meta.title.len() <= 80);
    assert_eq!(meta.title, "a".repeat(80));
}

#[test]
fn test_auto_title_handles_multiline() {
    let (mgr, _dir) = make_manager();
    let msgs = vec![Message::user("第一行\n第二行\n第三行")];
    let id = mgr.save(None, &msgs, "/tmp", "gpt").unwrap();

    let meta = mgr.get_meta(&id).unwrap().unwrap();
    assert_eq!(meta.title, "第一行");
}

#[test]
fn test_display_line() {
    let meta = SessionMeta {
        id: "a1b2c3d4e5f6".to_string(),
        title: "Fix permission bug".to_string(),
        summary: "".to_string(),
        start_time: "2026-06-07T12:00:00Z".to_string(),
        end_time: None,
        message_count: 42,
        prompt_count: 3,
        cwd: "/home/project".to_string(),
        model_used: "gpt-4o".to_string(),
        tags: vec![],
        archived: false,
        parent_session_id: None,
        session_type: "main".to_string(),
        process_time_ms: 0,
        thought_time_ms: 0,
        mode: "build".to_string(),
        pinned_goal: None,
        goal_completed: false,
        pinned: false,
        pinned_at: String::new(),
        active_skills: vec![],
        workspace_mode: "direct".to_string(),
        isolation_kind: "none".to_string(),
        worktree_branch: String::new(),
        base_commit: String::new(),
        source_project_path: String::new(),
        created_at: "2026-06-07T12:00:00Z".to_string(),
        updated_at: "2026-06-07T12:30:00Z".to_string(),
    };
    let line = meta.display_line();
    assert!(line.contains("a1b2c3d4"));
    assert!(line.contains("42 msgs"));
    assert!(line.contains("Fix permission bug"));
    assert!(line.contains("/home/project"));
}

#[test]
fn test_display_line_archived() {
    let meta = SessionMeta {
        id: "a1b2c3d4e5f6".to_string(),
        title: "test".to_string(),
        summary: "".to_string(),
        start_time: "2026-06-07T12:00:00Z".to_string(),
        end_time: None,
        message_count: 1,
        prompt_count: 0,
        cwd: "/tmp".to_string(),
        model_used: "gpt".to_string(),
        tags: vec![],
        archived: true,
        parent_session_id: None,
        session_type: "main".to_string(),
        process_time_ms: 0,
        thought_time_ms: 0,
        mode: "build".to_string(),
        pinned_goal: None,
        goal_completed: false,
        pinned: false,
        pinned_at: String::new(),
        active_skills: vec![],
        workspace_mode: "direct".to_string(),
        isolation_kind: "none".to_string(),
        worktree_branch: String::new(),
        base_commit: String::new(),
        source_project_path: String::new(),
        created_at: "".to_string(),
        updated_at: "".to_string(),
    };
    let line = meta.display_line();
    assert!(line.starts_with("[archived]"));
}

#[test]
fn test_display_line_subagent() {
    let meta = SessionMeta {
        id: "s1s2s3s4s5s6".to_string(),
        title: "research sub-task".to_string(),
        summary: "".to_string(),
        start_time: "2026-06-07T12:00:00Z".to_string(),
        end_time: None,
        message_count: 5,
        prompt_count: 0,
        cwd: "/tmp".to_string(),
        model_used: "subagent".to_string(),
        tags: vec![],
        archived: false,
        parent_session_id: Some("parent123".to_string()),
        session_type: "subagent".to_string(),
        process_time_ms: 0,
        thought_time_ms: 0,
        mode: "build".to_string(),
        pinned_goal: None,
        goal_completed: false,
        pinned: false,
        pinned_at: String::new(),
        active_skills: vec![],
        workspace_mode: "direct".to_string(),
        isolation_kind: "none".to_string(),
        worktree_branch: String::new(),
        base_commit: String::new(),
        source_project_path: String::new(),
        created_at: "".to_string(),
        updated_at: "".to_string(),
    };
    let line = meta.display_line();
    assert!(
        line.contains("[sub]"),
        "subagent sessions should show [sub] tag, got: {}",
        line
    );
}

#[test]
fn test_save_subagent_creates_session() {
    let (mgr, _dir) = make_manager();
    let result = crate::subagent::SubagentResult {
        role_name: "test_role".to_string(),
        subagent_id: "sub-1".to_string(),
        output: "Found 3 files matching pattern".to_string(),
        last_text: "Found 3 files matching pattern".to_string(),
        iterations_used: 2,
        success: true,
        token_input: 0,
        token_output: 0,
    };
    let id = mgr.save_subagent("sub-1", &result).unwrap();
    assert!(!id.is_empty());

    let meta = mgr.get_meta(&id).unwrap().unwrap();
    assert_eq!(meta.session_type, "subagent");
    assert_eq!(meta.message_count, 2);
}

#[test]
fn test_cascading_delete() {
    let (mgr, _dir) = make_manager();

    // 1. Create a parent session
    let parent_id = mgr
        .save(None, &[Message::user("parent")], "/tmp", "gpt")
        .unwrap();

    // 2. Create a child session linked to parent
    let child_id = mgr
        .save_full(
            None,
            &[Message::user("child")],
            "/tmp",
            "gpt",
            Some(&parent_id),
            "subagent",
            None,
            None,
            None,
            true,
        )
        .unwrap();

    // Populate dependent database tables
    let db = mgr.storage.conn();

    // Insert parent records to satisfy foreign key constraints
    db.execute(
        "INSERT INTO agents (id, name, created_at, updated_at) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![
            "agent-1",
            "test agent",
            "2026-07-06T12:00:00Z",
            "2026-07-06T12:00:00Z"
        ],
    )
    .unwrap();

    db.execute(
        "INSERT INTO workflows (id, name, created_at, updated_at) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![
            "wf-1",
            "test workflow",
            "2026-07-06T12:00:00Z",
            "2026-07-06T12:00:00Z"
        ],
    )
    .unwrap();

    db.execute(
            "INSERT INTO cronjobs (id, name, cadence_type, cadence_value, prompt, permission_level, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params!["cron-1", "test cron", "daily", "12", "prompt", "standard", "2026-07-06T12:00:00Z"],
        ).unwrap();

    // recall_memory
    db.execute(
            "INSERT INTO recall_memory (id, session_id, role, content, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params!["rec-1", parent_id, "user", "some recall data", "2026-07-06T12:00:00Z"],
        ).unwrap();

    // conversation_summaries
    db.execute(
            "INSERT INTO conversation_summaries (id, session_id, summary, message_range, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params!["sum-1", parent_id, "some summary", "1-2", "2026-07-06T12:00:00Z"],
        ).unwrap();

    // agent_history
    db.execute(
            "INSERT INTO agent_history (id, agent_id, session_id, trigger, input, output, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params!["hist-1", "agent-1", parent_id, "manual", "input", "output", "2026-07-06T12:00:00Z"],
        ).unwrap();

    // workflow_runs
    db.execute(
            "INSERT INTO workflow_runs (id, workflow_id, session_id, started_at, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params!["run-1", "wf-1", parent_id, "now", "2026-07-06T12:00:00Z"],
        ).unwrap();

    // cronjob_runs
    db.execute(
            "INSERT INTO cronjob_runs (id, cronjob_id, session_id, started_at, status) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params!["cron-run-1", "cron-1", parent_id, "now", "success"],
        ).unwrap();

    // 3. Create dummy files on filesystem
    let session_fs = crate::paths::session_dir(&parent_id);
    std::fs::create_dir_all(&session_fs).unwrap();
    let snapshot_file = crate::paths::session_messages_snapshot_path(&parent_id);
    std::fs::write(&snapshot_file, "[]").unwrap();

    let prompt_fs = crate::paths::prompt_dir(&parent_id, "prompt-test");
    std::fs::create_dir_all(&prompt_fs).unwrap();
    let plan_file = prompt_fs.join("plan.md");
    std::fs::write(&plan_file, "plan content").unwrap();

    // Drop db lock before calling mgr methods (parking_lot::Mutex is NOT reentrant)
    drop(db);

    // Verify everything exists before deletion
    assert!(mgr.get_meta(&parent_id).unwrap().is_some());
    assert!(mgr.get_meta(&child_id).unwrap().is_some());

    let db = mgr.storage.conn();
    assert_eq!(
        db.query_row::<i64, _, _>(
            "SELECT COUNT(*) FROM recall_memory WHERE session_id = ?1",
            rusqlite::params![parent_id],
            |r| r.get(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(
        db.query_row::<i64, _, _>(
            "SELECT COUNT(*) FROM conversation_summaries WHERE session_id = ?1",
            rusqlite::params![parent_id],
            |r| r.get(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(
        db.query_row::<i64, _, _>(
            "SELECT COUNT(*) FROM agent_history WHERE session_id = ?1",
            rusqlite::params![parent_id],
            |r| r.get(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(
        db.query_row::<i64, _, _>(
            "SELECT COUNT(*) FROM workflow_runs WHERE session_id = ?1",
            rusqlite::params![parent_id],
            |r| r.get(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(
        db.query_row::<i64, _, _>(
            "SELECT COUNT(*) FROM cronjob_runs WHERE session_id = ?1",
            rusqlite::params![parent_id],
            |r| r.get(0)
        )
        .unwrap(),
        1
    );
    assert!(snapshot_file.exists());
    assert!(session_fs.exists());

    // Drop db lock before calling mgr.delete (parking_lot::Mutex is NOT reentrant)
    drop(db);

    // 4. Perform Delete
    let deleted = mgr.delete(&parent_id).unwrap();
    assert!(deleted);

    // Verify everything is deleted
    assert!(mgr.get_meta(&parent_id).unwrap().is_none());
    assert!(mgr.get_meta(&child_id).unwrap().is_none()); // child deleted recursively!

    let db = mgr.storage.conn();
    assert_eq!(
        db.query_row::<i64, _, _>(
            "SELECT COUNT(*) FROM recall_memory WHERE session_id = ?1",
            rusqlite::params![parent_id],
            |r| r.get(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        db.query_row::<i64, _, _>(
            "SELECT COUNT(*) FROM conversation_summaries WHERE session_id = ?1",
            rusqlite::params![parent_id],
            |r| r.get(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        db.query_row::<i64, _, _>(
            "SELECT COUNT(*) FROM agent_history WHERE session_id = ?1",
            rusqlite::params![parent_id],
            |r| r.get(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        db.query_row::<i64, _, _>(
            "SELECT COUNT(*) FROM workflow_runs WHERE session_id = ?1",
            rusqlite::params![parent_id],
            |r| r.get(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        db.query_row::<i64, _, _>(
            "SELECT COUNT(*) FROM cronjob_runs WHERE session_id = ?1",
            rusqlite::params![parent_id],
            |r| r.get(0)
        )
        .unwrap(),
        0
    );
    assert!(!snapshot_file.exists());
    assert!(!session_fs.exists());
}

#[test]
fn pre_allocate_subagent_session_then_finalize() {
    let (mgr, _dir) = make_manager();
    let parent = mgr.save(None, &make_messages(), "/tmp", "gpt").unwrap();
    {
        let db = mgr.storage.conn();
        db.execute(
            "UPDATE sessions SET project_id = ?1 WHERE id = ?2",
            rusqlite::params!["proj-weather", &parent],
        )
        .unwrap();
    }
    let (child_sid, child_pid) = mgr
        .pre_allocate_subagent_session("researcher", Some(&parent), Some("run-1"), Some("call-1"))
        .unwrap();

    // Session + prompt exist before any messages are written.
    let db = mgr.storage.conn();
    let exists: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM sessions WHERE id = ?1 AND session_type = 'subagent'",
            rusqlite::params![child_sid],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(exists, 1);
    let child_project: String = db
        .query_row(
            "SELECT project_id FROM sessions WHERE id = ?1",
            rusqlite::params![child_sid],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(child_project, "proj-weather");
    let child_cwd: String = db
        .query_row(
            "SELECT cwd FROM sessions WHERE id = ?1",
            rusqlite::params![child_sid],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(child_cwd, "/tmp");
    let prompt_status: String = db
        .query_row(
            "SELECT status FROM prompts WHERE id = ?1",
            rusqlite::params![child_pid],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(prompt_status, "running");
    drop(db);

    let store = crate::todo::SessionPlanStore::with_storage(Some(mgr.storage.clone()));
    store
        .write_plan(
            Some(&child_sid),
            vec!["Research step".into()],
            false,
            Some(&child_pid),
        )
        .unwrap();
    assert_eq!(
        store.active_source_prompt_id(Some(&child_sid)).as_deref(),
        Some(child_pid.as_str())
    );

    mgr.finalize_subagent_session(
        &child_sid,
        &child_pid,
        "researcher",
        &[Message {
            role: Role::Assistant,
            content: Some("done".into()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            model: None,
            metadata: None,
            reasoning: None,
            images: None,
        }],
    )
    .unwrap();

    let db = mgr.storage.conn();
    let status: String = db
        .query_row(
            "SELECT status FROM prompts WHERE id = ?1",
            rusqlite::params![child_pid],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(status, "completed");
    let msg_count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM session_messages WHERE session_id = ?1",
            rusqlite::params![child_sid],
            |r| r.get(0),
        )
        .unwrap();
    assert!(msg_count >= 2);
}

#[test]
fn snapshot_ref_serialization_matches_owned_messages_byte_for_byte() {
    let mut msg_with_extras = Message::assistant("answer");
    msg_with_extras.model = Some("deepseek-chat".into());
    msg_with_extras.reasoning = Some(ReasoningState::from_text("chain of thought"));
    msg_with_extras.metadata = Some(serde_json::json!({ "k": "v" }));
    let msgs = vec![
        Message::user("hello"),
        msg_with_extras,
        Message::tool("call_1".into(), "result".into(), Some("read_file".into())),
    ];
    let owned_bytes = serde_json::to_vec(&messages_for_snapshot(&msgs)).unwrap();
    let mut streamed = Vec::new();
    write_snapshot_messages(&mut streamed, &msgs).unwrap();
    assert_eq!(streamed, owned_bytes);
}

#[test]
fn incremental_session_save_preserves_prefix_and_handles_rewinds_and_edits() {
    let dir = tempfile::tempdir().unwrap();
    let storage =
        crate::memory::storage::Storage::new(dir.path().join("inc.db").to_str().unwrap()).unwrap();
    let mgr = SessionManager::new(storage);
    let mut msgs = vec![Message::user("first"), Message::assistant("reply 1")];
    let sid = mgr.save(None, &msgs, "/tmp", "m1").unwrap();

    // Capture rowid of msg_index=0 before appending a second turn.
    let initial_rowid: i64 = mgr
        .storage
        .conn()
        .query_row(
            "SELECT id FROM session_messages WHERE session_id = ?1 AND msg_index = 0",
            rusqlite::params![sid],
            |r| r.get(0),
        )
        .unwrap();

    // Append turn 2: msg_index=0..2 should NOT be deleted/rewritten!
    msgs.push(Message::user("second"));
    msgs.push(Message::assistant("reply 2"));
    mgr.save(Some(&sid), &msgs, "/tmp", "m1").unwrap();

    let after_append_rowid: i64 = mgr
        .storage
        .conn()
        .query_row(
            "SELECT id FROM session_messages WHERE session_id = ?1 AND msg_index = 0",
            rusqlite::params![sid],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        after_append_rowid, initial_rowid,
        "unchanged prefix rows must not be deleted & reinserted on append"
    );
    let resumed = mgr.resume(&sid).unwrap().unwrap();
    assert_eq!(resumed.messages.len(), 4);
    assert_eq!(resumed.messages[3].content.as_deref(), Some("reply 2"));

    // Edit in-place + rewind should accurately update only the changed tail.
    msgs.truncate(2);
    msgs[1] = Message::assistant("reply 1 edited");
    mgr.save(Some(&sid), &msgs, "/tmp", "m1").unwrap();
    let resumed2 = mgr.resume(&sid).unwrap().unwrap();
    assert_eq!(resumed2.messages.len(), 2);
    assert_eq!(resumed2.messages[0].content.as_deref(), Some("first"));
    assert_eq!(
        resumed2.messages[1].content.as_deref(),
        Some("reply 1 edited")
    );
}

#[test]
fn active_skills_persist_and_reload_in_session_meta() {
    let dir = tempfile::tempdir().unwrap();
    let storage =
        crate::memory::storage::Storage::new(dir.path().join("skills.db").to_str().unwrap())
            .unwrap();
    let mgr = SessionManager::new(storage);
    let sid = mgr
        .save(None, &[Message::user("hi")], "/tmp", "m1")
        .unwrap();

    assert!(mgr.get_active_skills(&sid).unwrap().is_empty());

    let skills = vec!["rust-patterns".to_string(), "tdd".to_string()];
    assert!(mgr.set_active_skills(&sid, &skills).unwrap());
    assert_eq!(mgr.get_active_skills(&sid).unwrap(), skills);

    let resumed = mgr.resume(&sid).unwrap().unwrap();
    assert_eq!(resumed.meta.active_skills, skills);

    assert!(mgr.set_active_skills(&sid, &[]).unwrap());
    assert!(mgr.get_active_skills(&sid).unwrap().is_empty());
}

#[test]
fn incremental_transcript_hasher_matches_full_prefix_sha256_byte_for_byte() {
    let mut hasher = IncrementalTranscriptHasher::new();
    assert_eq!(
        hasher.finalize_hex(),
        SessionManager::transcript_prefix_sha256(&[]).unwrap()
    );

    let mut asst = Message::assistant_with_tools(
        "checking file",
        vec![crate::types::ToolCall {
            id: "call_1".into(),
            call_type: "function".into(),
            function: crate::types::FunctionCall {
                name: "read_file".into(),
                arguments: r#"{"path":"src/lib.rs"}"#.into(),
            },
        }],
    );
    asst.model = Some("deepseek-reasoner".into());
    asst.reasoning = Some(ReasoningState::from_text("thought step"));
    asst.metadata = Some(serde_json::json!({ "tokens": 42 }));

    let mut user = Message::user("look at screenshot");
    user.images = Some(vec![crate::types::ImageAttachment {
        path: "/tmp/a.png".into(),
        mime_type: "image/png".into(),
        sha256: Some("abc123".into()),
        url: None,
    }]);

    let msgs = [
        user,
        asst,
        Message::tool(
            "call_1".into(),
            "fn main() {}".into(),
            Some("read_file".into()),
        ),
        Message::assistant("all good"),
    ];

    for i in 0..msgs.len() {
        hasher.push(&msgs[i]).unwrap();
        assert_eq!(
            hasher.finalize_hex(),
            SessionManager::transcript_prefix_sha256(&msgs[..=i]).unwrap(),
            "digest mismatch at prefix length {}",
            i + 1
        );
    }
}

#[test]
fn arc_prefix_cache_fast_path_and_purge_archived_cascade() {
    let dir = tempfile::tempdir().unwrap();
    let storage =
        crate::memory::storage::Storage::new(dir.path().join("arc_inc.db").to_str().unwrap())
            .unwrap();
    let mgr = SessionManager::new(storage);
    let initial = vec![Message::user("first"), Message::assistant("reply 1")];
    let sid = mgr.save(None, &initial, "/tmp", "m1").unwrap();
    let (prompt_id, _) = mgr.create_prompt(&sid, "m1").unwrap();

    let mut arc_msgs: Vec<Arc<Message>> = initial.into_iter().map(Arc::new).collect();
    arc_msgs.push(Arc::new(Message::user("second")));
    arc_msgs.push(Arc::new(Message::assistant("reply 2")));

    let mut hasher = IncrementalTranscriptHasher::from_arc_messages(&arc_msgs).unwrap();
    let hash1 = hasher.finalize_hex();

    mgr.save_live_model_window_checkpoint_arc(
        &sid,
        Some(&prompt_id),
        "m1",
        &arc_msgs,
        &[Message::user("second"), Message::assistant("reply 2")],
        Some(&hash1),
    )
    .unwrap();

    let row0_id_before: i64 = mgr
        .storage
        .conn()
        .query_row(
            "SELECT id FROM session_messages WHERE session_id = ?1 AND msg_index = 0",
            rusqlite::params![sid],
            |r| r.get(0),
        )
        .unwrap();

    // Append via live Arc<Message> fast-path (Weak::ptr_eq skips re-reading 0..4).
    let msg5 = Arc::new(Message::assistant("reply 2 continuation"));
    hasher.push(&msg5).unwrap();
    arc_msgs.push(msg5);
    let hash2 = hasher.finalize_hex();

    mgr.save_canonical_transcript_and_checkpoint_arc(
        &sid,
        &arc_msgs,
        &prompt_id,
        "m1",
        &[Message::assistant("reply 2 continuation")],
        Some(&hash2),
    )
    .unwrap();

    let row0_id_after: i64 = mgr
        .storage
        .conn()
        .query_row(
            "SELECT id FROM session_messages WHERE session_id = ?1 AND msg_index = 0",
            rusqlite::params![sid],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(row0_id_before, row0_id_after);

    let resumed = mgr.resume(&sid).unwrap().unwrap();
    assert_eq!(resumed.messages.len(), 5);
    let restored_window = mgr
        .load_model_window_checkpoint(&sid, &resumed.messages, "m1")
        .unwrap()
        .expect("checkpoint hash from IncrementalTranscriptHasher must validate");
    assert_eq!(restored_window.len(), 1);

    // Archive and purge_archived must cascade-delete session_messages too.
    mgr.archive(&sid).unwrap();
    assert_eq!(mgr.purge_archived().unwrap(), 1);
    let remaining_msgs: i64 = mgr
        .storage
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM session_messages WHERE session_id = ?1",
            rusqlite::params![sid],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(remaining_msgs, 0);
}

#[test]
fn session_artifacts_index_disk_discovery_and_path_resolution() {
    let (mgr, dir) = make_manager();
    let workspace = dir.path().join("proj");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("hello.rs"), "fn main() {}\n").unwrap();

    let sid = mgr
        .save(
            None,
            &[Message::user("plan this")],
            workspace.to_str().unwrap(),
            "gpt",
        )
        .unwrap();

    // 1. Write a bare plan.md via session artifacts dir and upsert into DB.
    let plan_path = crate::paths::redirect_if_session_artifact("plan.md", &sid);
    std::fs::write(&plan_path, "# My Plan\n").unwrap();
    let saved = mgr
        .upsert_artifact(
            &sid,
            Some("p1"),
            "plan.md",
            &plan_path,
            "plan.md",
            "write_file",
            10,
        )
        .unwrap();
    assert_eq!(saved.kind, "plan");

    // 2. Drop a shell-created CSV directly into `~/.agverse/sessions/<sid>/artifacts/`.
    let report_path = crate::paths::session_artifacts_dir(&sid).join("summary.csv");
    std::fs::write(&report_path, "a,b\n1,2\n").unwrap();

    let artifacts = mgr.list_artifacts(&sid).unwrap();
    assert_eq!(artifacts.len(), 2);
    assert!(
        artifacts
            .iter()
            .any(|a| a.name == "plan.md" && a.kind == "plan")
    );
    assert!(
        artifacts
            .iter()
            .any(|a| a.name == "summary.csv" && a.kind == "document")
    );

    // 3. Path resolution resolves both bare planning artifacts and session-relative files.
    assert_eq!(
        mgr.resolve_session_file_path(&sid, "plan.md").unwrap(),
        plan_path
    );
    assert_eq!(
        mgr.resolve_session_file_path(&sid, "hello.rs").unwrap(),
        workspace.join("hello.rs")
    );

    // 4. Deleting session cleans up both DB rows and `~/.agverse/sessions/<sid>/`.
    assert!(mgr.delete(&sid).unwrap());
    assert!(!crate::paths::session_dir(&sid).exists());
    let remaining: i64 = mgr
        .storage
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM session_artifacts WHERE session_id = ?1",
            rusqlite::params![sid],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(remaining, 0);
}

#[test]
fn deleting_isolated_session_cleans_up_cow_workspace() {
    let (mgr, dir) = make_manager();
    let project = dir.path().join("non_git_proj");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("doc.md"), "original\n").unwrap();

    let sid = format!("iso-del-{}", uuid::Uuid::new_v4());
    let meta_dir = crate::paths::session_worktree_meta_dir(&sid);
    let ws_dir = crate::paths::session_worktree_dir(&sid);
    let prov = crate::workspace_isolation::provision_isolated_workspace(
        &project, &meta_dir, &ws_dir, "chat", &sid,
    )
    .unwrap();
    assert_eq!(
        prov.isolation_kind,
        crate::workspace_isolation::IsolationKind::CowClone
    );

    mgr.save(
        Some(&sid),
        &[Message::user("edit doc")],
        ws_dir.to_str().unwrap(),
        "gpt",
    )
    .unwrap();
    mgr.set_workspace_isolation(
        &sid,
        crate::workspace_isolation::SessionWorkspaceMode::Isolated,
        prov.isolation_kind,
        None,
        None,
        Some(project.to_str().unwrap()),
    )
    .unwrap();

    std::fs::write(ws_dir.join("doc.md"), "updated\n").unwrap();
    let changes = mgr.get_workspace_changes(&sid).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].relative_path, "doc.md");

    let report = mgr.apply_workspace_changes_back(&sid).unwrap();
    assert_eq!(report.applied_count, 1);
    assert_eq!(
        std::fs::read_to_string(project.join("doc.md")).unwrap(),
        "updated\n"
    );

    assert!(mgr.delete(&sid).unwrap());
    assert!(
        !meta_dir.exists(),
        "deleting isolated session must clean up worktree/CoW directory"
    );
}

#[test]
fn append_cron_turn_accumulates_display_history_while_anchoring_fresh_model_window() {
    let (mgr, _dir) = make_manager();
    let sid = crate::cron::cron_session_id("job-abc");

    // Run #1
    mgr.append_cron_turn(
        &sid,
        "proj-1",
        "/tmp/proj-1",
        "openai/gpt-4o",
        "[Scheduled] Daily Digest",
        &[
            Message::user("[Scheduled · 08:00] Daily Digest\n\nCheck status"),
            Message::assistant("Run 1 OK: 0 issues."),
        ],
    )
    .unwrap();

    // Run #2 appends to the SAME chat session
    mgr.append_cron_turn(
        &sid,
        "proj-1",
        "/tmp/proj-1",
        "openai/gpt-4o",
        "[Scheduled] Daily Digest",
        &[
            Message::user("[Scheduled · 09:00] Daily Digest\n\nCheck status"),
            Message::assistant("Run 2 WARN: 1 failing test."),
        ],
    )
    .unwrap();

    let meta = mgr.get_meta(&sid).unwrap().expect("cron session exists");
    assert_eq!(meta.session_type, "cron");
    assert_eq!(meta.title, "[Scheduled] Daily Digest");

    let resumed = mgr.resume(&sid).unwrap().expect("resumed session");
    assert_eq!(
        resumed.messages.len(),
        4,
        "canonical chat transcript must accumulate all scheduled runs chronologically"
    );
    assert_eq!(
        resumed.messages[1].content.as_deref(),
        Some("Run 1 OK: 0 issues.")
    );
    assert_eq!(
        resumed.messages[3].content.as_deref(),
        Some("Run 2 WARN: 1 failing test.")
    );

    let window = mgr.model_context_messages_for_usage(&sid, "openai/gpt-4o");
    assert_eq!(
        window.len(),
        2,
        "model window checkpoint should stay anchored to the latest turn to prevent token bloat"
    );
    assert_eq!(
        window[1].content.as_deref(),
        Some("Run 2 WARN: 1 failing test.")
    );

    // Renaming and moving project preserves full history
    let synced = mgr
        .sync_cron_session_metadata(&sid, "proj-2", "/tmp/proj-2", "[Scheduled] Renamed Digest")
        .unwrap();
    assert!(synced);
    let updated_meta = mgr.get_meta(&sid).unwrap().unwrap();
    assert_eq!(updated_meta.title, "[Scheduled] Renamed Digest");
    let after_move = mgr.resume(&sid).unwrap().unwrap();
    assert_eq!(after_move.messages.len(), 4);
}

#[test]
fn save_live_transcript_arc_avoids_model_window_rewrite() {
    let (mgr, _dir) = make_manager();
    let initial = vec![Message::user("start"), Message::assistant("ack")];
    let sid = mgr.save(None, &initial, "/tmp", "mock").unwrap();
    let (pid, _) = mgr.create_prompt(&sid, "mock").unwrap();

    let live: Vec<Arc<Message>> = vec![
        Arc::new(Message::user("start")),
        Arc::new(Message::assistant("ack")),
        Arc::new(Message::user("turn 2")),
        Arc::new(Message::assistant("working...")),
    ];
    mgr.save_live_transcript_arc(&sid, Some(&pid), &live)
        .unwrap();

    // Must NOT create/rewrite a `session_model_windows` row on uncompacted mid-turn saves.
    assert_eq!(mgr.model_window_checkpoint_shape(&sid).unwrap(), None);
    let resumed = mgr.resume(&sid).unwrap().unwrap();
    assert_eq!(resumed.messages.len(), 4);
    assert_eq!(resumed.prompts.last().unwrap().status, "running");
}

#[test]
fn mid_run_steer_stays_in_same_prompt_without_turn_index_gaps() {
    let (mgr, _dir) = make_manager();
    let sid = mgr
        .save(
            None,
            &[Message::user("turn 1"), Message::assistant("reply 1")],
            "/tmp",
            "mock",
        )
        .unwrap();
    let (pid2, turn_idx2) = mgr.create_prompt(&sid, "mock").unwrap();
    assert_eq!(turn_idx2, 1);

    let transcript = vec![
        Arc::new(Message::user("turn 1")),
        Arc::new(Message::assistant("reply 1")),
        Arc::new(Message::user("turn 2")),
        Arc::new(Message::assistant("partial")),
        Arc::new(Message::user("[USER STEER MID-RUN]\n\nfocus on tests")),
        Arc::new(Message::assistant("final after steer")),
    ];
    mgr.save_canonical_transcript_for_prompt_arc(&sid, &transcript, &pid2)
        .unwrap();
    mgr.finish_prompt(&pid2, "completed", &serde_json::json!({}))
        .unwrap();

    let resumed = mgr.resume(&sid).unwrap().unwrap();
    assert_eq!(
        resumed.prompts.len(),
        2,
        "mid-run steer must stay inside the active prompt"
    );
    assert_eq!(resumed.prompts[1].id, pid2);
    assert_eq!(resumed.prompts[1].turn_index, 1);
    assert_eq!(resumed.prompts[1].messages.len(), 4);
}

#[test]
fn resume_rescues_orphaned_messages_without_matching_prompt() {
    let (mgr, _dir) = make_manager();
    let sid = mgr
        .save(
            None,
            &[
                Message::user("p0"),
                Message::assistant("a0"),
                Message::user("p1"),
                Message::assistant("a1"),
            ],
            "/tmp",
            "mock",
        )
        .unwrap();
    let before = mgr.resume(&sid).unwrap().unwrap();
    let orphan_pid = before.prompts[1].id.clone();

    // Simulate missing `prompts` row while `session_messages` still reference it.
    mgr.storage
        .conn()
        .execute(
            "DELETE FROM prompts WHERE id = ?1",
            rusqlite::params![orphan_pid],
        )
        .unwrap();

    let rescued = mgr.resume(&sid).unwrap().unwrap();
    assert_eq!(
        rescued.messages.len(),
        4,
        "orphan messages must not be dropped"
    );
    assert_eq!(rescued.prompts.len(), 2);
    assert_eq!(rescued.prompts[1].id, orphan_pid);
    assert_eq!(
        rescued.prompts[1].messages[0].content.as_deref(),
        Some("p1")
    );
}

#[test]
fn resume_page_keyset_pagination_headers_and_ui_decode() {
    let (mgr, _dir) = make_manager();
    let mut msgs = Vec::new();
    for i in 0..8 {
        let mut u = Message::user(&format!("User question #{i}"));
        if i == 7 {
            u.images = Some(vec![crate::types::ImageAttachment {
                path: "images/img-1.png".into(),
                mime_type: "image/png".into(),
                sha256: Some("abc123".into()),
                url: None,
            }]);
        }
        let mut a = Message::assistant(&format!("Assistant answer #{i}"));
        a.reasoning = Some(crate::types::ReasoningState {
            text: Some("secret chain of thought".into()),
            summary: Some("short summary".into()),
            encrypted_content: Some("opaque-blob".into()),
            signature: Some("sig-1".into()),
        });
        msgs.push(u);
        msgs.push(a);
    }
    let sid = mgr.save(None, &msgs, "/tmp", "claude").unwrap();

    // Page 1: tail 3 prompts + all 8 lightweight headers.
    let page1 = mgr.resume_page(&sid, None, 3).unwrap().unwrap();
    assert_eq!(page1.total_prompts, 8);
    assert!(page1.has_more);
    assert_eq!(page1.prompts.len(), 3);
    assert_eq!(page1.prompts[0].turn_index, 5);
    assert_eq!(page1.prompts[2].turn_index, 7);
    assert_eq!(page1.oldest_turn_index, Some(5));
    assert_eq!(page1.prompt_headers.len(), 8);
    assert_eq!(page1.prompt_headers[0].user_preview, "User question #0");

    // UI decode strips `_reasoning` while keeping `_images` in `metadata`.
    let last_user = &page1.prompts[2].messages[0];
    let last_asst = &page1.prompts[2].messages[1];
    assert!(
        last_user
            .metadata
            .as_ref()
            .and_then(|m| m.get(IMAGES_METADATA_KEY))
            .is_some(),
        "_images must remain in metadata for frontend rendering"
    );
    assert!(last_asst.reasoning.is_none());
    assert!(
        last_asst
            .metadata
            .as_ref()
            .and_then(|m| m.get(REASONING_METADATA_KEY))
            .is_none(),
        "_reasoning must be stripped in UI page decode"
    );

    // Page 2: older 3 prompts before turn_index 5 (turns 2, 3, 4).
    let page2 = mgr
        .resume_page(&sid, page1.oldest_turn_index, 3)
        .unwrap()
        .unwrap();
    assert!(page2.has_more);
    assert_eq!(
        page2
            .prompts
            .iter()
            .map(|p| p.turn_index)
            .collect::<Vec<_>>(),
        vec![2, 3, 4]
    );
    assert!(page2.prompt_headers.is_empty());

    // Page 3: remaining 2 prompts before turn_index 2 (turns 0, 1).
    let page3 = mgr
        .resume_page(&sid, page2.oldest_turn_index, 3)
        .unwrap()
        .unwrap();
    assert!(!page3.has_more);
    assert_eq!(
        page3
            .prompts
            .iter()
            .map(|p| p.turn_index)
            .collect::<Vec<_>>(),
        vec![0, 1]
    );
}

#[test]
fn usage_snapshot_persists_loads_and_clears_on_rewind() {
    let (mgr, _dir) = make_manager();
    let sid = mgr
        .save(
            None,
            &[
                Message::user("first"),
                Message::assistant("first reply"),
                Message::user("second"),
                Message::assistant("second reply"),
            ],
            "/tmp",
            "mock",
        )
        .unwrap();
    assert!(mgr.load_usage_snapshot(&sid).unwrap().is_none());

    let mut snap = crate::context::ContextUsageSnapshot::empty(128_000);
    snap.used_tokens = 4_321;
    snap.conversation_tokens = 2_100;
    mgr.save_usage_snapshot(&sid, &snap).unwrap();

    let loaded = mgr
        .load_usage_snapshot(&sid)
        .unwrap()
        .expect("cached usage");
    assert_eq!(loaded.used_tokens, 4_321);
    assert_eq!(loaded.conversation_tokens, 2_100);

    let second_pid = mgr.resume(&sid).unwrap().unwrap().prompts[1].id.clone();
    mgr.truncate_before_prompt(&sid, &second_pid).unwrap();
    assert!(
        mgr.load_usage_snapshot(&sid).unwrap().is_none(),
        "rewind must invalidate cached usage snapshot"
    );
}

#[test]
fn delete_cleans_up_agent_conversation_foreign_keys() {
    let (mgr, _dir) = make_manager();
    let sid = mgr
        .save(None, &[Message::user("hello")], "/tmp", "mock")
        .unwrap();

    {
        let db = mgr.storage.conn();
        let now = Utc::now().to_rfc3339();
        db.execute(
            "INSERT INTO agents (id, name, system_prompt, created_at, updated_at) \
                 VALUES ('agent-1', 'Alpha', 'prompt', ?1, ?1)",
            rusqlite::params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO agent_conversations \
                 (id, agent_id, session_id, title, created_at, updated_at) \
                 VALUES ('conv-1', 'agent-1', ?1, 'Chat', ?2, ?2)",
            rusqlite::params![sid, now],
        )
        .unwrap();
        db.execute(
                "INSERT INTO agent_messages \
                 (id, schema_version, context_id, from_agent_id, from_revision_id, from_display_name, \
                  to_agent_id, to_revision_id, to_display_name, kind, parts, correlation_id, \
                  source_conversation_id, target_conversation_id, idempotency_key, hop_count, created_at) \
                 VALUES ('msg-1', '1', 'ctx-1', 'agent-1', 'rev-1', 'Alpha', \
                  'agent-1', 'rev-1', 'Alpha', 'request', '[]', 'corr-1', \
                  'conv-1', 'conv-1', 'idem-1', 0, ?1)",
                rusqlite::params![now],
            )
            .unwrap();
        db.execute(
                "INSERT INTO agent_message_tasks \
                 (id, message_id, recipient_agent_id, recipient_conversation_id, status, created_at, updated_at) \
                 VALUES ('task-1', 'msg-1', 'agent-1', 'conv-1', 'pending', ?1, ?1)",
                rusqlite::params![now],
            )
            .unwrap();
    }

    assert!(
        mgr.delete(&sid).unwrap(),
        "deleting a session referenced by agent_conversations/agent_messages must not fail FK constraints"
    );
    assert!(mgr.get_meta(&sid).unwrap().is_none());
}

#[test]
fn hot_session_cache_hits_and_invalidates_and_display_line_handles_utf8() {
    let (mgr, _dir) = make_manager();
    let sid = mgr
        .save(
            Some("会话短"),
            &[Message::user("hello"), Message::assistant("world")],
            "/tmp",
            "mock",
        )
        .unwrap();
    // Must never panic on short/multi-byte UTF-8 session IDs.
    let meta = mgr.get_meta(&sid).unwrap().unwrap();
    let line = meta.display_line();
    assert!(line.contains("会话短"));

    // First load populates HotSessionCache; second load reuses exact same Arc<Message> pointers.
    let first = mgr.resume_messages_arc(&sid).unwrap().unwrap();
    let second = mgr.resume_messages_arc(&sid).unwrap().unwrap();
    assert_eq!(first.messages.len(), 2);
    assert!(
        Arc::ptr_eq(&first.messages[0], &second.messages[0]),
        "second resume_messages_arc must hit HotSessionCache with zero-copy Arc reuse"
    );

    // Precomputed full-transcript hash validates model-window checkpoint in O(1).
    let hash = first.prefix_sha256();
    mgr.save_model_window_checkpoint_arc(
        &sid,
        "mock",
        &first.messages,
        &[Message::user("compacted summary")],
        Some(&hash),
    )
    .unwrap();
    let window = mgr
        .load_model_window_checkpoint_arc(&sid, &second.messages, "mock", Some(&hash))
        .unwrap()
        .expect("precomputed hash must validate checkpoint");
    assert_eq!(window.len(), 1);

    // Deleting invalidates HotSessionCache.
    assert!(mgr.delete(&sid).unwrap());
    assert!(mgr.resume_messages_arc(&sid).unwrap().is_none());
}

#[test]
fn delete_session_with_agverse_owned_reflection_fact_does_not_deadlock() {
    let (mgr, dir) = make_manager();
    let sid = mgr
        .save(
            None,
            &[Message::user("remember my rust preference")],
            "/tmp",
            "mock",
        )
        .unwrap();
    let agverse_md = dir.path().join("agverse.md");
    std::fs::write(
        &agverse_md,
        "- User prefers Rust for systems code\n- Keep unrelated fact\n",
    )
    .unwrap();

    {
        let db = mgr.storage.conn();
        let now = Utc::now().to_rfc3339();
        db.execute(
                "INSERT INTO archival_memory (id, content, created_at) VALUES ('arch-1', 'User prefers Rust for systems code', ?1)",
                rusqlite::params![now],
            )
            .unwrap();
        db.execute(
                "INSERT INTO reflection_facts (fact_key, content, section, archival_id, agverse_owned, created_at) \
                 VALUES ('fact-1', 'User prefers Rust for systems code', 'Preferences', 'arch-1', 1, ?1)",
                rusqlite::params![now],
            )
            .unwrap();
        db.execute(
                "INSERT INTO reflection_fact_sources (fact_key, session_id, created_at) VALUES ('fact-1', ?1, ?2)",
                rusqlite::params![sid, now],
            )
            .unwrap();
    }

    // Previously this deadlocked forever because `agverse_edit.finish()` attempted
    // to lock `self.storage.conn()` while the outer transaction's `db` guard was still alive.
    let (deleted, _) = mgr
        .delete_returning_recall_ids_with_agverse_path(&sid, &agverse_md)
        .unwrap();
    assert!(deleted);
    assert!(mgr.get_meta(&sid).unwrap().is_none());

    let updated_md = std::fs::read_to_string(&agverse_md).unwrap();
    assert!(!updated_md.contains("User prefers Rust for systems code"));
    assert!(updated_md.contains("Keep unrelated fact"));

    let pending_ops: i64 = mgr
        .storage
        .conn()
        .query_row("SELECT COUNT(*) FROM reflection_file_operations", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        pending_ops, 0,
        "journal row must be cleaned up by agverse_edit.finish()"
    );
}
