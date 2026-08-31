use std::sync::Arc;

use crate::agent_registry::AgentDef;
use crate::memory::storage::Storage;

use super::room::{
    ChannelCommand, ChannelRoom, CommandOutcome, FakeExecutor, ListScope, ObserveCursor,
    SpeakerOutput,
};
use super::{AgentTurnStatus, ChannelEntryType, ChannelRunStatus, USER_AUTHOR};

fn room_with_agents() -> (tempfile::TempDir, ChannelRoom, Arc<FakeExecutor>) {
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
    let executor = Arc::new(FakeExecutor::default());
    let room = ChannelRoom::new(storage, executor.clone());
    (directory, room, executor)
}

fn create_team(room: &ChannelRoom) -> String {
    match room
        .command(ChannelCommand::CreateChannel {
            title: "Auth".into(),
            agent_ids: vec!["coder".into(), "reviewer".into()],
            lead_agent_id: "coder".into(),
            project_id: Some("__adhoc_chat__".into()),
            idempotency_key: "create-team".into(),
        })
        .expect("create")
    {
        CommandOutcome::ChannelCreated { channel_id } => channel_id,
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn create_channel_is_idempotent() {
    let (_dir, room, _) = room_with_agents();
    let first = room
        .command(ChannelCommand::CreateChannel {
            title: "Auth".into(),
            agent_ids: vec!["coder".into()],
            lead_agent_id: "coder".into(),
            project_id: Some("__adhoc_chat__".into()),
            idempotency_key: "same".into(),
        })
        .unwrap();
    let second = room
        .command(ChannelCommand::CreateChannel {
            title: "Other".into(),
            agent_ids: vec!["coder".into()],
            lead_agent_id: "coder".into(),
            project_id: Some("__adhoc_chat__".into()),
            idempotency_key: "same".into(),
        })
        .unwrap();
    assert_eq!(first, second);
    let listed = room
        .list(ListScope {
            project_id: "__adhoc_chat__".into(),
            after_updated_at: None,
            limit: None,
        })
        .unwrap();
    assert_eq!(listed.items.len(), 1);
}

#[test]
fn ensure_direct_reuses_latest() {
    let (_dir, room, _) = room_with_agents();
    let CommandOutcome::DirectOpened {
        channel_id,
        created,
    } = room
        .command(ChannelCommand::EnsureDirect {
            agent_id: "coder".into(),
            project_id: "__adhoc_chat__".into(),
            idempotency_key: "d1".into(),
        })
        .unwrap()
    else {
        panic!("direct");
    };
    assert!(created);
    let CommandOutcome::DirectOpened {
        channel_id: again,
        created: created_again,
    } = room
        .command(ChannelCommand::EnsureDirect {
            agent_id: "coder".into(),
            project_id: "__adhoc_chat__".into(),
            idempotency_key: "d2".into(),
        })
        .unwrap()
    else {
        panic!("direct");
    };
    assert_eq!(channel_id, again);
    assert!(!created_again);
}

#[test]
fn post_message_runs_or_queues_and_returns_immediately() {
    let (_dir, room, executor) = room_with_agents();
    let channel_id = create_team(&room);
    let CommandOutcome::PostAccepted {
        run_id: first,
        queue_position,
        ..
    } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "A".into(),
            mentions: Vec::new(),
            idempotency_key: "a".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post a");
    };
    assert_eq!(queue_position, 0);
    assert_eq!(executor.scheduled(), vec![first.clone()]);
    let CommandOutcome::PostAccepted {
        run_id: second,
        queue_position: queued_at,
        ..
    } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "B".into(),
            mentions: Vec::new(),
            idempotency_key: "b".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post b");
    };
    assert_eq!(queued_at, 0);
    let snap = room.snapshot(&channel_id).unwrap();
    assert_eq!(snap.active_run.unwrap().run.id, first);
    assert_eq!(snap.queued_runs.len(), 1);
    assert_eq!(snap.queued_runs[0].run_id, second);
    assert_eq!(snap.queued_runs[0].queue_position, 0);
}

#[test]
fn duplicate_post_does_not_create_a_second_run() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    let first = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "hello".into(),
            mentions: Vec::new(),
            idempotency_key: "once".into(),
            ask_everyone: None,
        })
        .unwrap();
    let second = room
        .command(ChannelCommand::PostMessage {
            channel_id,
            text: "hello".into(),
            mentions: Vec::new(),
            idempotency_key: "once".into(),
            ask_everyone: None,
        })
        .unwrap();
    assert_eq!(first, second);
}

#[test]
fn later_queued_user_post_is_not_in_prior_run_projection() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    let CommandOutcome::PostAccepted { run_id: run_a, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "A".into(),
            mentions: Vec::new(),
            idempotency_key: "a".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("a");
    };
    let CommandOutcome::PostAccepted { run_id: run_b, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "B".into(),
            mentions: Vec::new(),
            idempotency_key: "b".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("b");
    };
    room.command(ChannelCommand::PostMessage {
        channel_id: channel_id.clone(),
        text: "C".into(),
        mentions: Vec::new(),
        idempotency_key: "c".into(),
        ask_everyone: None,
    })
    .unwrap();
    room.finish_speaker(&run_a, "coder", SpeakerOutput::reply("done A"))
        .unwrap();
    room.finish_speaker(&run_a, "reviewer", SpeakerOutput::Pass)
        .unwrap();
    let projected = room.project_run(&run_b, "coder").unwrap();
    let blob = projected
        .history
        .iter()
        .map(|message| format!("{:?} {:?}", message.role, message.content))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(blob.contains("done A"), "{blob}");
    assert!(
        projected.trusted_system_context.contains("B") || blob.contains("User:\nB"),
        "run B goal missing:\n{}\n{blob}",
        projected.trusted_system_context
    );
    assert!(
        !blob.contains("User:\nC")
            && !projected
                .trusted_system_context
                .contains("Current run goal: C"),
        "later queued C leaked into B projection:\n{}\n{blob}",
        projected.trusted_system_context
    );
}

#[test]
fn membership_change_does_not_rewrite_running_speaker_order() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    crate::agent_registry::create(
        room.store().storage(),
        &AgentDef {
            id: "debugger".into(),
            name: "Debugger".into(),
            ..AgentDef::default()
        },
    )
    .unwrap();
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "go".into(),
            mentions: Vec::new(),
            idempotency_key: "go".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };
    let before = room.snapshot(&channel_id).unwrap();
    let plan = before
        .active_run
        .as_ref()
        .unwrap()
        .turns
        .iter()
        .map(|turn| turn.agent_id.clone())
        .collect::<Vec<_>>();
    room.command(ChannelCommand::AddMember {
        channel_id: channel_id.clone(),
        agent_id: "debugger".into(),
    })
    .unwrap();
    let after = room.snapshot(&channel_id).unwrap();
    let after_plan = after
        .active_run
        .unwrap()
        .turns
        .iter()
        .map(|turn| turn.agent_id.clone())
        .collect::<Vec<_>>();
    assert_eq!(plan, after_plan);
    assert_eq!(run_id, before.active_run.unwrap().run.id);
}

#[test]
fn recover_interrupted_blocks_stale_approval() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "need tools".into(),
            mentions: vec!["coder".into()],
            idempotency_key: "tools".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };
    room.store()
        .set_run_status(&run_id, ChannelRunStatus::WaitingApproval, "")
        .unwrap();
    let interrupted = room.recover_interrupted().unwrap();
    assert_eq!(interrupted, vec![run_id.clone()]);
    let err = room
        .command(ChannelCommand::ResolveApproval {
            channel_id: channel_id.clone(),
            run_id: run_id.clone(),
            approved: true,
        })
        .expect_err("stale approval");
    assert!(err.to_string().contains("no longer valid"));
    let turn_id = room.turns(&run_id).unwrap()[0].id.clone();
    let retried = room
        .command(ChannelCommand::RetryTurn {
            channel_id,
            run_id: run_id.clone(),
            turn_id,
        })
        .unwrap();
    assert!(matches!(retried, CommandOutcome::TurnRetryAccepted { .. }));
    assert_eq!(
        room.store().run(&run_id).unwrap().status,
        ChannelRunStatus::Running
    );
}

#[test]
fn speaker_failure_cancels_remaining_and_keeps_error_post() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "work".into(),
            mentions: Vec::new(),
            idempotency_key: "work".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };
    room.finish_speaker(&run_id, "coder", SpeakerOutput::reply("first"))
        .unwrap();
    let run = room
        .finish_speaker(
            &run_id,
            "reviewer",
            SpeakerOutput::Fail {
                error: "boom".into(),
            },
        )
        .unwrap();
    assert_eq!(run.status, ChannelRunStatus::CompletedWithErrors);
    let snap = room.snapshot(&channel_id).unwrap();
    assert!(
        snap.entries.iter().any(|entry| {
            entry.entry_type == ChannelEntryType::AgentPost
                && entry.text().is_empty()
                && entry.payload.get("error").and_then(|value| value.as_str()) == Some("boom")
        }),
        "{:?}",
        snap.entries
    );
    let view = snap.active_run.or(None);
    let _ = view;
    let stored = room.store().run(&run_id).unwrap();
    assert!(!stored.outcome_json.is_empty());
}

#[test]
fn speaker_failure_does_not_post_swarm_budget_as_agent_speech() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "work".into(),
            mentions: Vec::new(),
            idempotency_key: "budget-fail".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };
    room.finish_speaker(
        &run_id,
        "coder",
        SpeakerOutput::Fail {
            error: "swarm turn budget exhausted".into(),
        },
    )
    .unwrap();
    let snap = room.snapshot(&channel_id).unwrap();
    let fail = snap
        .entries
        .iter()
        .find(|entry| entry.entry_type == ChannelEntryType::AgentPost)
        .expect("fail post");
    assert_eq!(fail.text(), "");
    assert_eq!(
        fail.payload.get("error").and_then(|value| value.as_str()),
        Some("This run ran out of turns")
    );
}

#[test]
fn pass_does_not_overwrite_summary_with_quiet_room() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "ask".into(),
            mentions: Vec::new(),
            idempotency_key: "ask".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };
    room.finish_speaker(&run_id, "coder", SpeakerOutput::reply("answer"))
        .unwrap();
    let run = room
        .finish_speaker(&run_id, "reviewer", SpeakerOutput::Pass)
        .unwrap();
    assert_eq!(run.status, ChannelRunStatus::Completed);
    assert!(!run.summary.contains("stayed quiet"), "{}", run.summary);
    assert!(run.summary.contains("replies"), "{}", run.summary);
}

#[test]
fn stop_is_idempotent_and_promotes_queue() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    let CommandOutcome::PostAccepted { run_id: first, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "A".into(),
            mentions: Vec::new(),
            idempotency_key: "a".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("a");
    };
    room.command(ChannelCommand::PostMessage {
        channel_id: channel_id.clone(),
        text: "B".into(),
        mentions: Vec::new(),
        idempotency_key: "b".into(),
        ask_everyone: None,
    })
    .unwrap();
    let stopped = room
        .command(ChannelCommand::StopRun {
            channel_id: channel_id.clone(),
            run_id: Some(first.clone()),
        })
        .unwrap();
    let stopped_again = room
        .command(ChannelCommand::StopRun {
            channel_id: channel_id.clone(),
            run_id: Some(first),
        })
        .unwrap();
    assert_eq!(stopped, stopped_again);
    let snap = room.snapshot(&channel_id).unwrap();
    assert_eq!(
        snap.active_run.unwrap().run.status,
        ChannelRunStatus::Running
    );
}

#[test]
fn observe_replays_overlay_after_lost_events() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    room.command(ChannelCommand::PostMessage {
        channel_id: channel_id.clone(),
        text: "hi".into(),
        mentions: vec!["coder".into()],
        idempotency_key: "hi".into(),
        ask_everyone: None,
    })
    .unwrap();
    room.set_live_turn(
        &channel_id,
        super::room::LiveTurn {
            turn_id: "t1".into(),
            agent_id: "coder".into(),
            overlay_revision: 0,
            blocks: vec![serde_json::json!({"text": "streaming"})],
        },
    );
    let delta = room
        .observe(
            &channel_id,
            ObserveCursor {
                entry_sequence: 0,
                overlay_revision: 0,
            },
        )
        .unwrap();
    assert!(!delta.live_turns.is_empty());
    assert!(
        delta
            .entries
            .iter()
            .any(|entry| entry.author == USER_AUTHOR)
    );
}

#[test]
fn concurrent_sequence_allocation_does_not_collide() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    let left = room.store().clone();
    let right = room.store().clone();
    let id = channel_id.clone();
    let a = std::thread::spawn(move || {
        left.append_entry(
            &id,
            None,
            ChannelEntryType::UserPost,
            USER_AUTHOR,
            serde_json::json!({ "text": "one" }),
        )
    });
    let id = channel_id.clone();
    let b = std::thread::spawn(move || {
        right.append_entry(
            &id,
            None,
            ChannelEntryType::UserPost,
            USER_AUTHOR,
            serde_json::json!({ "text": "two" }),
        )
    });
    let first = a.join().unwrap().unwrap();
    let second = b.join().unwrap().unwrap();
    assert_ne!(first.sequence, second.sequence);
}

#[test]
fn stop_cancels_the_in_flight_run_token() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "A".into(),
            mentions: Vec::new(),
            idempotency_key: "a".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };
    let token = room.run_cancel_token(&run_id);
    assert!(!token.is_cancelled());
    room.command(ChannelCommand::StopRun {
        channel_id,
        run_id: Some(run_id.clone()),
    })
    .unwrap();
    assert!(token.is_cancelled());
    assert!(room.run_cancel_token(&run_id).is_cancelled());
}

#[test]
fn recover_interrupted_promotes_the_next_queued_run() {
    let (_dir, room, executor) = room_with_agents();
    let channel_id = create_team(&room);
    let CommandOutcome::PostAccepted { run_id: first, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "A".into(),
            mentions: Vec::new(),
            idempotency_key: "a".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("a");
    };
    let CommandOutcome::PostAccepted { run_id: second, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "B".into(),
            mentions: Vec::new(),
            idempotency_key: "b".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("b");
    };
    let interrupted = room.recover_interrupted().unwrap();
    assert_eq!(interrupted, vec![first.clone()]);
    assert_eq!(
        room.store().run(&first).unwrap().status,
        ChannelRunStatus::Failed
    );
    let snap = room.snapshot(&channel_id).unwrap();
    let active = snap.active_run.expect("promoted run");
    assert_eq!(active.run.id, second.clone());
    assert_eq!(active.run.status, ChannelRunStatus::Running);
    assert!(snap.queued_runs.is_empty());
    assert_eq!(executor.scheduled(), vec![first, second]);
}

#[test]
fn concurrent_posts_queue_instead_of_failing() {
    let (_dir, room, executor) = room_with_agents();
    let channel_id = create_team(&room);
    let left = room.clone();
    let right = room.clone();
    let id_a = channel_id.clone();
    let id_b = channel_id.clone();
    let a = std::thread::spawn(move || {
        left.command(ChannelCommand::PostMessage {
            channel_id: id_a,
            text: "A".into(),
            mentions: Vec::new(),
            idempotency_key: "a".into(),
            ask_everyone: None,
        })
    });
    let b = std::thread::spawn(move || {
        right.command(ChannelCommand::PostMessage {
            channel_id: id_b,
            text: "B".into(),
            mentions: Vec::new(),
            idempotency_key: "b".into(),
            ask_everyone: None,
        })
    });
    let first = a.join().unwrap().expect("post a");
    let second = b.join().unwrap().expect("post b");
    assert!(matches!(first, CommandOutcome::PostAccepted { .. }));
    assert!(matches!(second, CommandOutcome::PostAccepted { .. }));
    let snap = room.snapshot(&channel_id).unwrap();
    assert!(snap.active_run.is_some());
    assert_eq!(snap.queued_runs.len(), 1);
    assert_eq!(executor.scheduled().len(), 1);
}

#[test]
fn delegation_card_does_not_count_as_unread() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    room.command(ChannelCommand::PostMessage {
        channel_id: channel_id.clone(),
        text: "A".into(),
        mentions: vec!["coder".into()],
        idempotency_key: "a".into(),
        ask_everyone: None,
    })
    .unwrap();
    room.store()
        .append_entry(
            &channel_id,
            None,
            ChannelEntryType::DelegationCard,
            "coder",
            serde_json::json!({ "text": "asked debugger" }),
        )
        .unwrap();
    room.store()
        .append_entry(
            &channel_id,
            None,
            ChannelEntryType::AgentPost,
            "coder",
            serde_json::json!({ "text": "done" }),
        )
        .unwrap();
    let snap = room.snapshot(&channel_id).unwrap();
    assert_eq!(snap.read_state.unread_count, 1);
}

#[test]
fn unread_counts_entries_outside_the_snapshot_window() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    room.command(ChannelCommand::PostMessage {
        channel_id: channel_id.clone(),
        text: "A".into(),
        mentions: vec!["coder".into()],
        idempotency_key: "a".into(),
        ask_everyone: None,
    })
    .unwrap();
    for index in 0..81 {
        room.store()
            .append_entry(
                &channel_id,
                None,
                ChannelEntryType::AgentPost,
                "coder",
                serde_json::json!({ "text": format!("reply {index}") }),
            )
            .unwrap();
    }
    let snap = room.snapshot(&channel_id).unwrap();
    assert_eq!(snap.entries.len(), 80);
    assert_eq!(snap.read_state.unread_count, 81);
}

#[test]
fn at_all_requires_every_member_instead_of_optional_room_talk() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    room.command(ChannelCommand::PostMessage {
        channel_id: channel_id.clone(),
        text: "@all ship it".into(),
        mentions: Vec::new(),
        idempotency_key: "all".into(),
        ask_everyone: None,
    })
    .unwrap();
    let snap = room.snapshot(&channel_id).unwrap();
    let plan: super::SpeakerPlan =
        serde_json::from_str(&snap.active_run.unwrap().run.speaker_plan_json).unwrap();
    assert_eq!(plan.agent_ids.len(), 2);
    assert!(!plan.optional_reply);
}

#[test]
fn list_shows_agent_name_for_a_direct_channel() {
    let (_dir, room, _) = room_with_agents();
    room.command(ChannelCommand::EnsureDirect {
        agent_id: "coder".into(),
        project_id: "__adhoc_chat__".into(),
        idempotency_key: "direct-name".into(),
    })
    .unwrap();
    let listed = room
        .list(ListScope {
            project_id: "__adhoc_chat__".into(),
            after_updated_at: None,
            limit: None,
        })
        .unwrap();
    assert_eq!(listed.items[0].title, "Coder");
    assert!(listed.items[0].is_direct);
}

#[test]
fn all_channel_turns_share_the_channel_workspace_path() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "hello".into(),
            mentions: Vec::new(),
            idempotency_key: "share-ws".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };
    let coder = room.project_run(&run_id, "coder").unwrap();
    let reviewer = room.project_run(&run_id, "reviewer").unwrap();
    assert_eq!(coder.workspace_path, reviewer.workspace_path);
    assert!(coder.workspace_path.contains(&channel_id));
    assert!(coder.trusted_system_context.contains(&coder.workspace_path));
    assert!(
        reviewer
            .trusted_system_context
            .contains(&reviewer.workspace_path)
    );
}

#[test]
fn finish_speaker_attaches_workspace_artifacts_for_the_next_turn() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "make a script".into(),
            mentions: Vec::new(),
            idempotency_key: "artifacts".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };
    room.finish_speaker(
        &run_id,
        "coder",
        SpeakerOutput::reply("created pandas_demo.py"),
    )
    .unwrap();
    let entries = room.store().entries(&channel_id).unwrap();
    let post = entries
        .iter()
        .rev()
        .find(|entry| entry.entry_type == ChannelEntryType::AgentPost && entry.author == "coder")
        .expect("coder post");
    assert!(
        post.payload
            .get("artifacts")
            .and_then(|value| value.as_array())
            .is_some(),
        "AgentPost must carry an artifacts list: {}",
        post.payload
    );
}

#[test]
fn speaker_reply_persists_tool_transcript_on_the_agent_post() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "what env".into(),
            mentions: Vec::new(),
            idempotency_key: "env".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };
    let messages = vec![
        crate::types::Message::assistant_with_tools(
            "<think>check python</think>",
            vec![crate::types::ToolCall {
                id: "call-1".into(),
                call_type: "function".into(),
                function: crate::types::FunctionCall {
                    name: "shell".into(),
                    arguments: "{\"command\":\"python --version\"}".into(),
                },
            }],
        ),
        crate::types::Message::tool(
            "call-1".into(),
            "Python 3.11.7".into(),
            Some("shell".into()),
        ),
        crate::types::Message::assistant("Python 3.11.7 via anaconda"),
    ];
    room.finish_speaker(
        &run_id,
        "coder",
        SpeakerOutput::Reply {
            text: "Python 3.11.7 via anaconda".into(),
            messages,
        },
    )
    .unwrap();
    let post = room
        .store()
        .entries(&channel_id)
        .unwrap()
        .into_iter()
        .rev()
        .find(|entry| entry.entry_type == ChannelEntryType::AgentPost && entry.author == "coder")
        .expect("coder post");
    let stored = post
        .payload
        .get("messages")
        .and_then(|value| value.as_array())
        .expect("messages");
    assert_eq!(stored.len(), 3);
    assert!(
        stored.iter().any(|message| {
            message
                .get("tool_calls")
                .and_then(|value| value.as_array())
                .is_some()
        }),
        "{stored:?}"
    );
}

#[test]
fn unaddressed_implementers_without_a_reviewer_only_run_the_lead() {
    let directory = tempfile::tempdir().expect("tempdir");
    let storage =
        Storage::new(directory.path().join("test.db").to_str().expect("path")).expect("storage");
    for (id, name) in [("coder", "Coder"), ("writer", "Writer")] {
        crate::agent_registry::create(
            &storage,
            &crate::agent_registry::AgentDef {
                id: id.into(),
                name: name.into(),
                system_prompt: "You implement software.".into(),
                ..crate::agent_registry::AgentDef::default()
            },
        )
        .expect("agent");
    }
    let executor = Arc::new(FakeExecutor::default());
    let room = ChannelRoom::new(storage, executor);
    let channel_id = match room
        .command(ChannelCommand::CreateChannel {
            title: "pair".into(),
            agent_ids: vec!["coder".into(), "writer".into()],
            lead_agent_id: "coder".into(),
            project_id: Some("__adhoc_chat__".into()),
            idempotency_key: "pair".into(),
        })
        .unwrap()
    {
        CommandOutcome::ChannelCreated { channel_id } => channel_id,
        other => panic!("{other:?}"),
    };
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id,
            text: "write a script".into(),
            mentions: Vec::new(),
            idempotency_key: "one".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };
    let turns = room.turns(&run_id).unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].agent_id, "coder");
}

#[test]
fn reviewer_changes_request_queues_the_implementer_again() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id,
            text: "make a script".into(),
            mentions: Vec::new(),
            idempotency_key: "rework".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };
    room.finish_speaker(
        &run_id,
        "coder",
        SpeakerOutput::reply("created pandas_demo.py"),
    )
    .unwrap();
    room.finish_speaker(
        &run_id,
        "reviewer",
        SpeakerOutput::ChangesRequested {
            text: "min should be 25\nCHANGES_REQUESTED".into(),
            messages: Vec::new(),
        },
    )
    .unwrap();
    let turns = room.turns(&run_id).unwrap();
    let coder_turns: Vec<_> = turns
        .iter()
        .filter(|turn| turn.agent_id == "coder")
        .collect();
    assert_eq!(coder_turns.len(), 2, "{turns:?}");
    assert!(
        matches!(
            coder_turns[1].status,
            AgentTurnStatus::Queued | AgentTurnStatus::Running
        ),
        "{:?}",
        coder_turns[1].status
    );
}
