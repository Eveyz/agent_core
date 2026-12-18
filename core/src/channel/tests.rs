use crate::agent_registry::AgentDef;
use crate::memory::storage::Storage;
use crate::types::Role;

use super::{
    ChannelEntryType, ChannelRunMode, ChannelStore, CreateChannel, MemberProfile, MembershipRole,
    TurnOutcome, USER_AUTHOR, group_room_orchestration, is_silent_reply, mentioned_member_ids,
    parse_turn_outcome, project, resolve_responders, resolved_title, speaker_plan,
    store::list_artifacts_under, store::resolve_workspace_child, strip_outcome_from_messages,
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
fn unaddressed_team_defaults_to_lead_first() {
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
    assert_eq!(plan.agent_ids, ["coder"]);
    assert!(!plan.optional_reply);
    assert_eq!(plan.mode, ChannelRunMode::SingleOwner);
}

#[test]
fn mentions_route_directly_to_named_members() {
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
    assert_eq!(plan.mode, ChannelRunMode::SingleOwner);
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
    assert!(is_silent_reply("(pass)"));
    assert!(is_silent_reply("pass"));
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
    assert_eq!(visible_turn_text("(pass)"), None);
    assert_eq!(visible_turn_text("```\nNO_REPLY\n```"), None);
    assert_eq!(visible_turn_text("VERIFIED"), None);
    assert_eq!(visible_turn_text("NO_RESPONSE"), None);
    assert!(is_silent_reply("NO_RESPONSE"));
    assert_eq!(
        visible_turn_text("Created pandas_demo.py\nCOMPLETED").as_deref(),
        Some("Created pandas_demo.py")
    );
    assert_eq!(
        visible_turn_text("NO_REPLY\nI have nothing to add.").as_deref(),
        Some("I have nothing to add.")
    );
    assert_eq!(
        visible_turn_text("min should be 25\nCHANGES_REQUESTED").as_deref(),
        Some("min should be 25")
    );
    assert_eq!(
        visible_turn_text("pandas_demo.py was not found\nBLOCKED").as_deref(),
        Some("pandas_demo.py was not found")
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
    assert!(prompt.contains("(pass)"));
    assert!(prompt.contains("not to you specifically"));
    assert!(prompt.contains("@Coder"));
    assert!(prompt.contains("@Reviewer"));
    assert!(prompt.contains("write @TheirName"));
}

#[test]
fn mentioned_member_ids_match_at_tokens_to_current_members() {
    let members = vec![
        MemberProfile::from_id("coder"),
        MemberProfile::from_id("reviewer"),
    ];
    assert_eq!(
        mentioned_member_ids("@reviewer please review", &members),
        vec!["reviewer".to_string()]
    );
    assert_eq!(
        mentioned_member_ids("@Reviewer, take a look.", &members),
        vec!["reviewer".to_string()]
    );
    assert_eq!(mentioned_member_ids("@all go", &members).len(), 2);
    assert!(mentioned_member_ids("coder already asked", &members).is_empty());
}

#[test]
fn resolve_responders_invites_the_room_until_someone_is_named() {
    let members = vec![
        MemberProfile::from_id("coder"),
        MemberProfile::from_id("reviewer"),
    ];
    assert_eq!(
        resolve_responders(&members, &["hello team".into()]),
        vec!["coder".to_string(), "reviewer".to_string()]
    );
    assert_eq!(
        resolve_responders(
            &members,
            &["hello team".into(), "@reviewer please look".into()]
        ),
        vec!["reviewer".to_string()]
    );
    assert_eq!(
        resolve_responders(&members, &["@all let's go".into()]).len(),
        2
    );
}

#[test]
fn trailing_outcome_token_is_stripped_from_the_last_assistant_message() {
    let mut messages = vec![
        crate::types::Message::assistant("checking files\nNO_REPLY"),
        crate::types::Message::assistant("I'll wait for a decision.\nCOMPLETED"),
    ];
    strip_outcome_from_messages(&mut messages);
    assert_eq!(messages[0].content.as_deref(), Some("checking files"));
    assert_eq!(
        messages[1].content.as_deref(),
        Some("I'll wait for a decision.")
    );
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

#[test]
fn parse_turn_outcome_strips_markdown_and_punctuation_on_final_line() {
    assert_eq!(
        parse_turn_outcome("all checks pass\n**VERIFIED.**"),
        TurnOutcome::Verified
    );
    assert_eq!(parse_turn_outcome("_NO_REPLY_:"), TurnOutcome::Silent);
    assert_eq!(
        parse_turn_outcome("done\n`COMPLETED`!"),
        TurnOutcome::Completed
    );
    assert_eq!(
        parse_turn_outcome("needs fix\n**CHANGES_REQUESTED**."),
        TurnOutcome::ChangesRequested
    );
    assert_eq!(
        parse_turn_outcome("missing dependency\n_BLOCKED_!"),
        TurnOutcome::Blocked
    );
}

#[test]
fn non_git_workspace_collect_artifacts_skips_heavy_build_dirs() {
    let directory = tempfile::tempdir().expect("tempdir");
    let root = directory.path();
    std::fs::write(root.join("report.md"), "# hi\n").unwrap();
    for dir in [
        "node_modules/pkg",
        "target/debug",
        "dist",
        "build",
        ".venv/lib",
        "__pycache__",
    ] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
        std::fs::write(root.join(dir).join("ignored.txt"), "x").unwrap();
    }
    let artifacts = list_artifacts_under(root).unwrap();
    let paths: Vec<_> = artifacts.iter().map(|a| a.relative_path.as_str()).collect();
    assert_eq!(paths, vec!["report.md"]);
}

fn run_git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git command");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn git_worktree_clean_has_zero_artifacts_and_apply_back_syncs_committed_changes() {
    let directory = tempfile::tempdir().expect("tempdir");
    let repo = directory.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init"]);
    run_git(&repo, &["config", "user.email", "test@example.com"]);
    run_git(&repo, &["config", "user.name", "Test User"]);

    for i in 0..20 {
        std::fs::write(
            repo.join(format!("file_{i:02}.txt")),
            format!("initial {i}\n"),
        )
        .unwrap();
    }
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "initial 20 files"]);
    let head = run_git(&repo, &["rev-parse", "HEAD"]);

    let storage =
        Storage::new(directory.path().join("test.db").to_str().expect("path")).expect("storage");
    crate::agent_registry::create(
        &storage,
        &AgentDef {
            id: "coder".into(),
            name: "Coder".into(),
            ..AgentDef::default()
        },
    )
    .expect("agent");
    let now = chrono::Utc::now().to_rfc3339();
    storage
        .conn()
        .execute(
            "INSERT INTO projects (id, name, path, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?4)",
            rusqlite::params!["proj-1", "Test Repo", repo.to_string_lossy(), now],
        )
        .unwrap();

    let channels_root = directory.path().join("channels");
    let store = ChannelStore::with_channels_dir(storage, &channels_root);
    let channel = store.create_direct("coder", "proj-1").expect("channel");

    let recorded_base =
        std::fs::read_to_string(channels_root.join(&channel.id).join(".agverse-base-commit"))
            .expect("base commit file");
    assert_eq!(recorded_base.trim(), head);

    // Clean worktree with 20 unmodified repo files MUST report 0 artifacts.
    assert!(store.list_artifacts(&channel.id).unwrap().is_empty());
    assert_eq!(
        store.apply_back(&channel.id).unwrap(),
        "No workspace changes to apply."
    );

    // Modify, add, rename, and delete files, then COMMIT inside the channel worktree.
    let worktree = channels_root.join(&channel.id).join("workspace");
    std::fs::write(worktree.join("file_01.txt"), "modified in channel\n").unwrap();
    std::fs::write(worktree.join("added.txt"), "brand new\n").unwrap();
    run_git(&worktree, &["mv", "file_02.txt", "renamed_02.txt"]);
    run_git(&worktree, &["rm", "file_03.txt"]);
    run_git(&worktree, &["add", "."]);
    run_git(&worktree, &["commit", "-m", "channel edits"]);

    let artifacts = store.list_artifacts(&channel.id).unwrap();
    let artifact_paths: Vec<_> = artifacts.iter().map(|a| a.relative_path.as_str()).collect();
    assert_eq!(
        artifact_paths,
        vec!["added.txt", "file_01.txt", "renamed_02.txt"]
    );

    let msg = store.apply_back(&channel.id).unwrap();
    assert!(msg.contains("path(s)"), "unexpected message: {msg}");
    assert_eq!(
        std::fs::read_to_string(repo.join("file_01.txt")).unwrap(),
        "modified in channel\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("added.txt")).unwrap(),
        "brand new\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("renamed_02.txt")).unwrap(),
        "initial 2\n"
    );
    assert!(!repo.join("file_02.txt").exists());
    assert!(!repo.join("file_03.txt").exists());
    assert_eq!(
        std::fs::read_to_string(repo.join("file_00.txt")).unwrap(),
        "initial 0\n"
    );

    // Deleting channel cleans worktree, channel/<short_id> branch, dir, and DB rows.
    let short_id = &channel.id[..8];
    store.delete(&channel.id).unwrap();
    assert!(!channels_root.join(&channel.id).exists());
    let branch_exists = std::process::Command::new("git")
        .args([
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/channel/{short_id}"),
        ])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success();
    assert!(!branch_exists, "channel branch should be deleted");
    assert!(store.get(&channel.id).is_err());
}

#[cfg(unix)]
#[test]
fn symlinks_pointing_outside_workspace_are_rejected() {
    let directory = tempfile::tempdir().expect("tempdir");
    let workspace = directory.path().join("workspace");
    let outside = directory.path().join("outside");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "top secret").unwrap();

    std::os::unix::fs::symlink(outside.join("secret.txt"), workspace.join("escape.txt")).unwrap();
    assert!(resolve_workspace_child(&workspace, "escape.txt").is_err());

    std::os::unix::fs::symlink(&outside, workspace.join("escape_dir")).unwrap();
    assert!(resolve_workspace_child(&workspace, "escape_dir/secret.txt").is_err());
}
