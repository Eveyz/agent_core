use crate::agent_registry::AgentDef;
use crate::memory::storage::Storage;
use crate::types::Role;

use super::{
    ChannelEntryType, ChannelRunMode, ChannelStore, CreateChannel, MembershipRole, TurnOutcome,
    USER_AUTHOR, group_room_orchestration, is_silent_reply, parse_turn_outcome, project,
    resolved_title, speaker_plan, store::list_artifacts_under, store::resolve_workspace_child,
    text_addresses_all, visible_turn_text,
};

fn store_with_agents() -> (tempfile::TempDir, ChannelStore) {
    let directory = tempfile::tempdir().expect("tempdir");
    let storage =
        Storage::new(directory.path().join("test.db").to_str().expect("path")).expect("storage");
    for (id, name) in [("coder", "Coder"), ("reviewer", "Reviewer")] {
        crate::agent_registry::create(
            &storage,
            &AgentDef {
                id: id.into(),
                name: name.into(),
                ..AgentDef::default()
            },
        )
        .expect("agent");
    }
    (directory, ChannelStore::new(storage))
}

#[test]
fn create_direct_is_not_merged_by_agent_and_project() {
    let (_directory, store) = store_with_agents();
    let first = store
        .create_direct("coder", "__adhoc_chat__")
        .expect("first");
    let second = store
        .create_direct("coder", "__adhoc_chat__")
        .expect("second");
    assert_ne!(first.id, second.id);
    assert!(first.is_direct());
    assert_eq!(first.members[0].role, MembershipRole::Lead);
}

#[test]
fn open_latest_direct_reuses_the_most_recent_single_member_channel() {
    let (_directory, store) = store_with_agents();
    let first = store
        .create_direct("coder", "__adhoc_chat__")
        .expect("first");
    let opened = store
        .open_latest_direct("coder", Some("__adhoc_chat__"))
        .expect("open");
    assert_eq!(opened.id, first.id);
    let created = store
        .create_direct("coder", "__adhoc_chat__")
        .expect("newer");
    let latest = store
        .open_latest_direct("coder", Some("__adhoc_chat__"))
        .expect("latest");
    assert_eq!(latest.id, created.id);
}

#[test]
fn adding_a_second_agent_upgrades_direct_without_changing_the_channel_id() {
    let (_directory, store) = store_with_agents();
    let channel = store
        .create_direct("coder", "__adhoc_chat__")
        .expect("direct");
    let team = store.add_member(&channel.id, "reviewer").expect("add");
    assert_eq!(team.id, channel.id);
    assert!(!team.is_direct());
    assert!(team.member("reviewer").is_some());
    let entries = store.entries(&team.id).expect("entries");
    assert_eq!(entries[0].entry_type, ChannelEntryType::MembershipEvent);
    assert!(
        store
            .latest_direct("coder", "__adhoc_chat__")
            .expect("latest")
            .is_none()
    );
}

#[test]
fn a_channel_allows_only_one_open_run() {
    let (_directory, store) = store_with_agents();
    let channel = store
        .create(CreateChannel {
            title: "Auth refactor".into(),
            project_id: "__adhoc_chat__".into(),
            agent_ids: vec!["coder".into(), "reviewer".into()],
            lead_agent_id: String::new(),
        })
        .expect("team");
    store
        .start_run(&channel.id, "coder", "Review auth")
        .expect("first run");
    let error = store
        .start_run(&channel.id, "reviewer", "Other work")
        .expect_err("second run");
    assert!(error.to_string().contains("already has an open run"));
}

#[test]
fn projection_maps_only_the_running_agent_posts_to_assistant() {
    let (_directory, store) = store_with_agents();
    let channel = store
        .create(CreateChannel {
            title: "Auth refactor".into(),
            project_id: "__adhoc_chat__".into(),
            agent_ids: vec!["coder".into(), "reviewer".into()],
            lead_agent_id: String::new(),
        })
        .expect("team");
    store
        .append_entry(
            &channel.id,
            None,
            ChannelEntryType::UserPost,
            USER_AUTHOR,
            serde_json::json!({ "text": "Review the authentication architecture." }),
        )
        .unwrap();
    let run = store
        .start_run(
            &channel.id,
            "coder",
            "Review the authentication architecture.",
        )
        .unwrap();
    store
        .append_entry(
            &channel.id,
            Some(&run.id),
            ChannelEntryType::AgentPost,
            "coder",
            serde_json::json!({ "text": "I will inspect the implementation." }),
        )
        .unwrap();
    store
        .append_entry(
            &channel.id,
            Some(&run.id),
            ChannelEntryType::AgentPost,
            "reviewer",
            serde_json::json!({ "text": "I found a token rotation issue." }),
        )
        .unwrap();
    let entries = store.entries(&channel.id).unwrap();
    let coder_ctx = project(
        &store.get(&channel.id).unwrap(),
        &run,
        "coder",
        &entries,
        "Fix the rotation issue.",
        None,
        Vec::new(),
        "/tmp/project",
        "rw",
    );
    let messages = coder_ctx.to_messages();
    let assistant: Vec<_> = messages
        .iter()
        .filter(|message| message.role == Role::Assistant)
        .collect();
    assert_eq!(assistant.len(), 1);
    assert_eq!(
        assistant[0].content.as_deref(),
        Some("I will inspect the implementation.")
    );
    assert!(messages.iter().any(|message| {
        message.role == Role::User
            && message
                .content
                .as_deref()
                .is_some_and(|text| text.contains("Agent reviewer:"))
    }));

    let reviewer_ctx = project(
        &store.get(&channel.id).unwrap(),
        &run,
        "reviewer",
        &entries,
        "Review the authentication architecture.",
        Some("Please verify the patch in auth.rs"),
        Vec::new(),
        "/tmp/project",
        "rw",
    );
    let reviewer_messages = reviewer_ctx.to_messages();
    let reviewer_assistant: Vec<_> = reviewer_messages
        .iter()
        .filter(|message| message.role == Role::Assistant)
        .collect();
    assert_eq!(reviewer_assistant.len(), 1);
    assert_eq!(
        reviewer_assistant[0].content.as_deref(),
        Some("I found a token rotation issue.")
    );
    assert!(reviewer_ctx.delegation.is_some());
}

#[test]
fn projection_omits_the_current_request_already_appended_to_the_timeline() {
    let (_directory, store) = store_with_agents();
    let channel = store
        .create_direct("coder", "__adhoc_chat__")
        .expect("direct");
    store
        .append_entry(
            &channel.id,
            None,
            ChannelEntryType::UserPost,
            USER_AUTHOR,
            serde_json::json!({ "text": "what kind of things we can do" }),
        )
        .unwrap();
    store
        .append_entry(
            &channel.id,
            None,
            ChannelEntryType::UserPost,
            USER_AUTHOR,
            serde_json::json!({ "text": "who are u" }),
        )
        .unwrap();
    let run = store.start_run(&channel.id, "coder", "who are u").unwrap();
    let entries = store.entries(&channel.id).unwrap();
    let messages = project(
        &store.get(&channel.id).unwrap(),
        &run,
        "coder",
        &entries,
        "who are u",
        None,
        Vec::new(),
        "/tmp/channel",
        "rw",
    )
    .to_messages();
    let user_texts: Vec<_> = messages
        .iter()
        .filter(|message| message.role == Role::User)
        .filter_map(|message| message.content.as_deref())
        .collect();
    assert_eq!(user_texts, ["User:\nwhat kind of things we can do"]);
}

#[test]
fn unaddressed_team_with_a_reviewer_runs_work_then_review() {
    let (_directory, store) = store_with_agents();
    let channel = store
        .create(CreateChannel {
            title: "coding".into(),
            project_id: "__adhoc_chat__".into(),
            agent_ids: vec!["coder".into(), "reviewer".into()],
            lead_agent_id: String::new(),
        })
        .expect("team");
    let plan = speaker_plan(&channel, &[]).expect("plan");
    assert_eq!(plan.agent_ids, ["coder", "reviewer"]);
    assert!(plan.optional_reply);
    assert_eq!(plan.mode, ChannelRunMode::WorkThenReview);
}

#[test]
fn mentions_address_only_those_members_and_require_a_reply() {
    let (_directory, store) = store_with_agents();
    let channel = store
        .create(CreateChannel {
            title: "coding".into(),
            project_id: "__adhoc_chat__".into(),
            agent_ids: vec!["coder".into(), "reviewer".into()],
            lead_agent_id: String::new(),
        })
        .expect("team");
    let plan = speaker_plan(&channel, &["reviewer".into()]).expect("plan");
    assert_eq!(plan.agent_ids, ["reviewer"]);
    assert!(!plan.optional_reply);
}

#[test]
fn a_direct_channel_always_requires_the_only_member() {
    let (_directory, store) = store_with_agents();
    let channel = store
        .create_direct("coder", "__adhoc_chat__")
        .expect("direct");
    let plan = speaker_plan(&channel, &[]).expect("plan");
    assert_eq!(plan.agent_ids, ["coder"]);
    assert!(!plan.optional_reply);
}

#[test]
fn at_all_in_text_is_detected() {
    assert!(text_addresses_all("@all let's go"));
    assert!(text_addresses_all("please look @all."));
    assert!(!text_addresses_all("call @allen"));
    assert!(!text_addresses_all("hello team"));
}

#[test]
fn untitled_direct_lists_the_agent_name() {
    let (_directory, store) = store_with_agents();
    let mut channel = store
        .create_direct("coder", "__adhoc_chat__")
        .expect("direct");
    channel.title.clear();
    assert_eq!(resolved_title(&channel, store.storage()), "Coder");
    channel.title = channel.id.clone();
    assert_eq!(resolved_title(&channel, store.storage()), "Coder");
    channel.title = channel.lead_agent_id.clone();
    assert_eq!(resolved_title(&channel, store.storage()), "Coder");
}

#[test]
fn team_keeps_its_real_title() {
    let (_directory, store) = store_with_agents();
    let channel = store
        .create(CreateChannel {
            title: "coding team".into(),
            project_id: "__adhoc_chat__".into(),
            agent_ids: vec!["coder".into(), "reviewer".into()],
            lead_agent_id: String::new(),
        })
        .expect("team");
    assert_eq!(resolved_title(&channel, store.storage()), "coding team");
}

#[test]
fn silent_replies_are_detected_even_when_fenced() {
    assert!(is_silent_reply("NO_REPLY"));
    assert!(is_silent_reply("  no_reply  "));
    assert!(is_silent_reply("```\nNO_REPLY\n```"));
    assert!(!is_silent_reply("I can help with that."));
    assert_eq!(
        parse_turn_outcome("looks good\nVERIFIED"),
        TurnOutcome::Verified
    );
    assert_eq!(
        parse_turn_outcome("min should be 25\nCHANGES_REQUESTED"),
        TurnOutcome::ChangesRequested
    );
    assert_eq!(
        parse_turn_outcome("pandas_demo.py was not found\nBLOCKED"),
        TurnOutcome::Blocked
    );
    assert_eq!(
        visible_turn_text("I'm the debugger on this team.\nVERIFIED").as_deref(),
        Some("I'm the debugger on this team.")
    );
    assert_eq!(visible_turn_text("NO_REPLY"), None);
    assert_eq!(visible_turn_text("```\nNO_REPLY\n```"), None);
    assert_eq!(visible_turn_text("VERIFIED"), None);
    assert_eq!(
        visible_turn_text("Created pandas_demo.py\nCOMPLETED").as_deref(),
        Some("Created pandas_demo.py")
    );
}

#[test]
fn group_room_prompt_asks_unaddressed_members_to_stay_quiet() {
    let prompt = group_room_orchestration(
        "coding",
        "Reviewer",
        &["Coder".into(), "Reviewer".into()],
        true,
    );
    assert!(prompt.contains("NO_REPLY"));
    assert!(prompt.contains("not to you specifically"));
}

#[test]
fn user_facing_run_error_hides_swarm_budget_jargon() {
    assert_eq!(
        super::user_facing_run_error("swarm turn budget exhausted"),
        "This run ran out of turns"
    );
    assert_eq!(
        super::user_facing_run_error("swarm message budget exhausted"),
        "This run ran out of messages"
    );
    assert!(!super::user_facing_run_error("swarm run 'abc' is not running").contains("swarm"));
}

#[test]
fn removing_the_lead_promotes_another_member() {
    let (_directory, store) = store_with_agents();
    let channel = store
        .create(CreateChannel {
            title: "coding".into(),
            project_id: "__adhoc_chat__".into(),
            agent_ids: vec!["coder".into(), "reviewer".into()],
            lead_agent_id: String::new(),
        })
        .expect("team");
    let updated = store.remove_member(&channel.id, "coder").expect("remove");
    assert_eq!(updated.lead_agent_id, "reviewer");
    assert_eq!(updated.members.len(), 1);
    assert!(store.remove_member(&updated.id, "reviewer").is_err());
}

#[test]
fn updating_a_channel_changes_title_and_instructions() {
    let (_directory, store) = store_with_agents();
    let channel = store
        .create_direct("coder", "__adhoc_chat__")
        .expect("direct");
    let updated = store
        .update(&channel.id, Some("Night shift"), Some("Ship the patch."))
        .expect("update");
    assert_eq!(updated.title, "Night shift");
    assert_eq!(updated.instructions, "Ship the patch.");
}

#[test]
fn artifact_paths_cannot_escape_the_workspace() {
    let root = std::path::Path::new("/tmp/channel-workspace");
    assert!(resolve_workspace_child(root, "../secret").is_err());
    assert!(resolve_workspace_child(root, "/etc/passwd").is_err());
    assert_eq!(
        resolve_workspace_child(root, "notes.md").expect("ok"),
        root.join("notes.md")
    );
}

#[test]
fn list_artifacts_under_returns_relative_file_paths() {
    let directory = tempfile::tempdir().expect("tempdir");
    std::fs::write(directory.path().join("pandas_demo.py"), "print(1)\n").unwrap();
    let artifacts = list_artifacts_under(directory.path()).unwrap();
    assert!(
        artifacts
            .iter()
            .any(|artifact| artifact.relative_path == "pandas_demo.py"),
        "{artifacts:?}"
    );
}
