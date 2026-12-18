use std::sync::Arc;

use crate::agent_registry::AgentDef;
use crate::memory::storage::Storage;

use super::room::{
    ChannelCommand, ChannelRoom, CommandOutcome, FakeExecutor, ListScope, ObserveCursor,
    SpeakerOutput,
};
use super::{AgentTurnKind, AgentTurnStatus, ChannelEntryType, ChannelRunStatus, USER_AUTHOR};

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
    let projected = room.project_run(&run_b, "coder").unwrap();
    let blob = projected
        .history
        .iter()
        .map(|message| format!("{:?} {:?}", message.role, message.content))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(blob.contains("done A"), "{blob}");
    assert!(
        projected.trailing_turn_context.contains("B")
            || projected.trusted_system_context.contains("B")
            || blob.contains("User:\nB"),
        "run B goal missing:\n{}\n{}\n{blob}",
        projected.trusted_system_context,
        projected.trailing_turn_context
    );
    assert!(
        !blob.contains("User:\nC")
            && !projected
                .trusted_system_context
                .contains("Current run goal: C")
            && !projected
                .trailing_turn_context
                .contains("Current run goal: C"),
        "later queued C leaked into B projection:\n{}\n{}\n{blob}",
        projected.trusted_system_context,
        projected.trailing_turn_context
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
            ask_everyone: Some(true),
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
            ask_everyone: Some(true),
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
    room.command(ChannelCommand::UpdateSettings {
        channel_id: channel_id.clone(),
        title: None,
        instructions: Some("work then review".into()),
    })
    .unwrap();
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

#[test]
fn speaker_post_hides_the_trailing_outcome_token() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "@coder write a demo".into(),
            mentions: vec!["coder".into()],
            idempotency_key: "hide-token".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };
    room.finish_speaker(
        &run_id,
        "coder",
        SpeakerOutput::Reply {
            text: "I'll wait for a decision.\nCOMPLETED".into(),
            messages: vec![crate::types::Message::assistant(
                "I'll wait for a decision.\nCOMPLETED",
            )],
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
    assert_eq!(
        post.payload.get("text").and_then(|value| value.as_str()),
        Some("I'll wait for a decision.")
    );
    let stored = post
        .payload
        .get("messages")
        .and_then(|value| value.as_array())
        .expect("messages");
    assert_eq!(
        stored[0].get("content").and_then(|value| value.as_str()),
        Some("I'll wait for a decision.")
    );
}

#[test]
fn plain_text_at_mention_in_reply_does_not_auto_queue_turns() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id,
            text: "@coder write a demo".into(),
            mentions: vec!["coder".into()],
            idempotency_key: "mention-handoff".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };
    let before = room.turns(&run_id).unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].agent_id, "coder");
    let finished = room
        .finish_speaker(
            &run_id,
            "coder",
            SpeakerOutput::reply("Plan complete; next step would involve @reviewer\nCOMPLETED"),
        )
        .unwrap();
    // Plain prose `@reviewer` must NOT wake reviewer — only explicit `handoff_to` delegates.
    assert_eq!(finished.status, ChannelRunStatus::Completed);
    let turns = room.turns(&run_id).unwrap();
    assert_eq!(
        turns.len(),
        1,
        "prose @mention must not enqueue extra turns: {turns:?}"
    );
}

#[test]
fn discussion_room_lets_the_first_speaker_pass() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    room.command(ChannelCommand::UpdateSettings {
        channel_id: channel_id.clone(),
        title: None,
        instructions: Some("群聊".into()),
    })
    .unwrap();
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id,
            text: "hello everyone".into(),
            mentions: Vec::new(),
            idempotency_key: "room-hello".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };
    let turns = room.turns(&run_id).unwrap();
    assert_eq!(turns.len(), 2);
    assert!(
        turns
            .iter()
            .all(|turn| turn.kind == AgentTurnKind::Optional)
    );
    room.finish_speaker(&run_id, "coder", SpeakerOutput::Pass)
        .unwrap();
    let after = room.turns(&run_id).unwrap();
    assert_eq!(after[0].status, AgentTurnStatus::Passed);
    assert!(matches!(
        after[1].status,
        AgentTurnStatus::Queued | AgentTurnStatus::Running
    ));
}

#[test]
fn discussion_roundtable_stops_after_single_wave_without_snowballing() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    room.store()
        .set_collaboration_mode(&channel_id, "roundtable")
        .unwrap();
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id,
            text: "hello everyone".into(),
            mentions: Vec::new(),
            idempotency_key: "room-round".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };
    room.finish_speaker(
        &run_id,
        "coder",
        SpeakerOutput::reply("Here is my take (cc @reviewer)"),
    )
    .unwrap();
    let finished = room
        .finish_speaker(&run_id, "reviewer", SpeakerOutput::reply("And my take"))
        .unwrap();
    assert_eq!(finished.status, ChannelRunStatus::Completed);
    let turns = room.turns(&run_id).unwrap();
    assert_eq!(
        turns.len(),
        2,
        "roundtable must complete in 1 wave without opening round 2/3: {turns:?}"
    );
}

#[test]
fn handoff_dag_enforces_max_depth_and_lead_synthesizes_multi_specialist_fanout() {
    let (_dir, room, _) = room_with_agents();
    for (id, name) in [("analyst", "Analyst"), ("writer", "Writer")] {
        crate::agent_registry::create(
            room.store().storage(),
            &AgentDef {
                id: id.into(),
                name: name.into(),
                ..AgentDef::default()
            },
        )
        .unwrap();
    }
    let CommandOutcome::ChannelCreated { channel_id } = room
        .command(ChannelCommand::CreateChannel {
            title: "Research".into(),
            agent_ids: vec![
                "coder".into(),
                "reviewer".into(),
                "analyst".into(),
                "writer".into(),
            ],
            lead_agent_id: "coder".into(),
            project_id: Some("__adhoc_chat__".into()),
            idempotency_key: "dag-team".into(),
        })
        .unwrap()
    else {
        panic!("create");
    };
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id,
            text: "research and audit this".into(),
            mentions: Vec::new(),
            idempotency_key: "dag-run".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };

    // Lead (depth 0) fans out to 2 specialists (depth 1).
    assert!(
        room.enqueue_handoff_turn(&run_id, "coder", "reviewer", "audit code", &[])
            .unwrap()
    );
    assert!(
        room.enqueue_handoff_turn(&run_id, "coder", "analyst", "analyze metrics", &[])
            .unwrap()
    );
    // Duplicate handoff to already-queued specialist is rejected cleanly.
    assert!(
        !room
            .enqueue_handoff_turn(&run_id, "coder", "reviewer", "duplicate", &[])
            .unwrap()
    );
    room.finish_speaker(&run_id, "coder", SpeakerOutput::reply("Delegating now"))
        .unwrap();

    // Reviewer (depth 1) hands off to writer (depth 2) — allowed (depth == MAX_HANDOFF_DEPTH).
    assert!(
        room.enqueue_handoff_turn(&run_id, "reviewer", "writer", "draft summary", &[])
            .unwrap()
    );
    room.finish_speaker(&run_id, "reviewer", SpeakerOutput::reply("Audit done"))
        .unwrap();
    room.finish_speaker(&run_id, "analyst", SpeakerOutput::reply("Metrics done"))
        .unwrap();

    // Writer (depth 2 == MAX_HANDOFF_DEPTH) attempting to bounce back is hard-blocked!
    assert!(
        !room
            .enqueue_handoff_turn(&run_id, "writer", "reviewer", "please re-check", &[])
            .unwrap()
    );
    let after_writer = room
        .finish_speaker(&run_id, "writer", SpeakerOutput::reply("Draft done"))
        .unwrap();
    // Because Lead fanned out to 2+ specialists, Lead gets 1 final synthesis turn at MAX_HANDOFF_DEPTH!
    assert_eq!(after_writer.status, ChannelRunStatus::Running);
    assert_eq!(after_writer.current_speaker, "coder");
    let synth_turn = room
        .turns(&run_id)
        .unwrap()
        .into_iter()
        .last()
        .expect("synthesis turn");
    assert_eq!(synth_turn.agent_id, "coder");
    assert_eq!(synth_turn.depth, super::MAX_HANDOFF_DEPTH);
    assert!(synth_turn.objective.contains("Synthesize"));

    // Lead cannot delegate again from the synthesis turn (depth == MAX_HANDOFF_DEPTH).
    assert!(
        !room
            .enqueue_handoff_turn(&run_id, "coder", "analyst", "one more pass", &[])
            .unwrap()
    );
    let done = room
        .finish_speaker(
            &run_id,
            "coder",
            SpeakerOutput::reply("Final unified report"),
        )
        .unwrap();
    assert_eq!(done.status, ChannelRunStatus::Completed);
}

#[test]
fn record_speaker_post_and_terminal_transitions_prune_live_turns() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "implement and review".into(),
            mentions: Vec::new(),
            idempotency_key: "prune-live".into(),
            ask_everyone: Some(true),
        })
        .unwrap()
    else {
        panic!("post");
    };

    room.set_live_turn(
        &channel_id,
        super::room::LiveTurn {
            turn_id: "live-coder".into(),
            agent_id: "coder".into(),
            overlay_revision: 0,
            blocks: vec![serde_json::json!({"text": "coding..."})],
        },
    );
    room.set_live_turn(
        &channel_id,
        super::room::LiveTurn {
            turn_id: "live-reviewer".into(),
            agent_id: "reviewer".into(),
            overlay_revision: 0,
            blocks: vec![serde_json::json!({"text": "standing by..."})],
        },
    );

    room.finish_speaker(&run_id, "coder", SpeakerOutput::reply("implemented"))
        .unwrap();
    let mid = room.snapshot(&channel_id).unwrap();
    assert_eq!(mid.live_turns.len(), 1);
    assert_eq!(mid.live_turns[0].agent_id, "reviewer");

    room.finish_speaker(&run_id, "reviewer", SpeakerOutput::Pass)
        .unwrap();
    let after = room.snapshot(&channel_id).unwrap();
    assert!(after.live_turns.is_empty());

    let delta = room
        .observe(
            &channel_id,
            ObserveCursor {
                entry_sequence: 0,
                overlay_revision: 1,
            },
        )
        .unwrap();
    assert!(delta.live_turns.is_empty());
    assert!(delta.cursor.overlay_revision > 2);
}

#[test]
fn update_turn_only_completes_active_turn_not_queued_followup() {
    let (dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id,
            text: "start".into(),
            mentions: Vec::new(),
            idempotency_key: "scoped-update-turn".into(),
            ask_everyone: Some(true),
        })
        .unwrap()
    else {
        panic!("post");
    };
    // Insert a second queued turn for coder while coder already has an active running turn.
    let db_path = dir.path().join("test.db");
    let storage = Storage::new(db_path.to_str().expect("path")).expect("storage");
    storage
        .conn()
        .execute(
            "INSERT INTO channel_agent_turns
             (id, run_id, agent_id, ordinal, required, status, started_at, completed_at, agent_post_id, error)
             VALUES (?1, ?2, 'coder', 99, 1, 'queued', NULL, NULL, NULL, '')",
            rusqlite::params!["followup-coder", run_id],
        )
        .unwrap();

    room.finish_speaker(&run_id, "coder", SpeakerOutput::reply("round 1 done"))
        .unwrap();
    let turns = room.turns(&run_id).unwrap();
    let followup = turns
        .iter()
        .find(|t| t.id == "followup-coder")
        .expect("followup turn should exist");
    assert_eq!(
        followup.status,
        AgentTurnStatus::Queued,
        "completing active turn must not clobber queued followup turn"
    );
}

#[test]
fn kv_cache_prefix_stays_invariant_while_trailing_context_updates() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);

    // Enable persona memory for coder and seed an entry so project_run injects real AgentMemory.
    room.store()
        .storage()
        .conn()
        .execute(
            "UPDATE agents SET memory_enabled = 1 WHERE id = 'coder'",
            [],
        )
        .unwrap();
    let mem_store =
        crate::agent_registry::AgentMemoryStore::without_embedding(room.store().storage().clone());
    let _ = mem_store.store(
        "coder",
        "coder",
        "assistant",
        "Always run cargo check before handing off Rust patches.",
        "channel_test",
    );

    let CommandOutcome::PostAccepted { run_id: run_a, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "Implement cargo check helper".into(),
            mentions: Vec::new(),
            idempotency_key: "kv-run-a".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post a");
    };
    let proj_a = room.project_run(&run_a, "coder").unwrap();

    // Update shared RoomBoard and complete run A, then start run B.
    let mut board = super::RoomBoard::default();
    board.goal = "Ship Grok-Bots channel".into();
    board.decisions.push("Use native handoff_to tool".into());
    board.updated_by = "Coder".into();
    room.store().save_room_board(&channel_id, &board).unwrap();

    room.finish_speaker(&run_a, "coder", SpeakerOutput::reply("First pass done"))
        .unwrap();

    let CommandOutcome::PostAccepted { run_id: run_b, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "Now add tests for cargo check helper".into(),
            mentions: Vec::new(),
            idempotency_key: "kv-run-b".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post b");
    };
    let proj_b = room.project_run(&run_b, "coder").unwrap();

    // Static system prefix must remain byte-for-byte identical for KV-Cache hits!
    assert_eq!(
        proj_a.trusted_system_context, proj_b.trusted_system_context,
        "system prefix drifted across turns"
    );
    // Human-readable roster names (not raw UUIDs) appear in static system context.
    assert!(proj_b.trusted_system_context.contains("@Coder"));
    assert!(proj_b.trusted_system_context.contains("@Reviewer"));
    // Dynamic state (RoomBoard, goal, recalled persona memory) lives in trailing context.
    assert!(
        proj_b
            .trailing_turn_context
            .contains("Use native handoff_to tool")
    );
    assert!(
        proj_b
            .trailing_turn_context
            .contains("Always run cargo check")
    );
    assert!(
        proj_b
            .trailing_turn_context
            .contains("Now add tests for cargo check helper")
    );
}

#[test]
fn projection_builds_rolling_summary_and_surfaces_mid_run_interjections() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);

    // Append > RECENT_ENTRY_LIMIT (12) earlier entries to trigger rolling summary.
    for i in 1..=15 {
        room.store()
            .append_entry(
                &channel_id,
                None,
                super::ChannelEntryType::UserPost,
                "user",
                serde_json::json!({ "text": format!("Historical decision #{i}") }),
            )
            .unwrap();
    }

    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "Execute the migration".into(),
            mentions: Vec::new(),
            idempotency_key: "steer-run".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };

    // Human interjects while the run is actively executing.
    let _ = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "Wait, keep backward compatibility with SQLite v1!".into(),
            mentions: Vec::new(),
            idempotency_key: "steer-interject".into(),
            ask_everyone: None,
        })
        .unwrap();

    let projected = room.project_run(&run_id, "coder").unwrap();
    assert!(
        projected
            .trailing_turn_context
            .contains("Earlier channel summary:"),
        "expected deterministic rolling summary when history > RECENT_ENTRY_LIMIT: {}",
        projected.trailing_turn_context
    );
    assert!(
        projected
            .trailing_turn_context
            .contains("Historical decision #1"),
        "expected older entry distilled into rolling summary"
    );
    assert!(
        projected
            .trailing_turn_context
            .contains("keep backward compatibility with SQLite v1"),
        "mid-run human interjection must surface in trailing context: {}",
        projected.trailing_turn_context
    );
}

#[tokio::test]
async fn native_channel_tools_handoff_pass_and_room_board_work_end_to_end() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "Audit the auth flow".into(),
            mentions: vec!["coder".into()],
            idempotency_key: "native-tools".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };

    let members = vec![
        super::MemberProfile {
            agent_id: "coder".into(),
            name: "Coder".into(),
            roles: vec![],
            description: "Builds code".into(),
            prompt: String::new(),
            skills: Vec::new(),
            model: String::new(),
        },
        super::MemberProfile {
            agent_id: "reviewer".into(),
            name: "Reviewer".into(),
            roles: vec![],
            description: "Reviews security".into(),
            prompt: String::new(),
            skills: Vec::new(),
            model: String::new(),
        },
    ];
    let ctx = super::ChannelToolContext::new(
        channel_id.clone(),
        run_id.clone(),
        "coder".into(),
        "Coder".into(),
        members,
        room.clone(),
    );
    let mut registry = crate::tools::ToolRegistry::new();
    super::register_channel_tools(&mut registry, ctx.clone());

    // 1. Update shared RoomBoard
    let board_out = registry
        .get("update_room_board")
        .unwrap()
        .execute(serde_json::json!({
            "goal": "Fix JWT refresh race",
            "status": "implementing",
            "add_decisions": ["Use atomic compare-and-swap on refresh token"],
            "add_artifacts": ["src/auth/refresh.rs"]
        }))
        .await
        .unwrap();
    assert!(board_out.contains("Fix JWT refresh race"));
    let persisted = room.store().load_room_board(&channel_id).unwrap();
    assert_eq!(persisted.goal, "Fix JWT refresh race");
    assert_eq!(persisted.artifacts, vec!["src/auth/refresh.rs"]);

    // 2. Structured handoff to @Reviewer with explicit task objective
    let handoff_out = registry
        .get("handoff_to")
        .unwrap()
        .execute(serde_json::json!({
            "target_agent": "@Reviewer",
            "task": "Verify concurrency safety of refresh.rs",
            "artifacts": ["src/auth/refresh.rs"]
        }))
        .await
        .unwrap();
    assert!(handoff_out.contains("@Reviewer"));

    let turns = room.turns(&run_id).unwrap();
    let rev_turn = turns
        .iter()
        .find(|t| t.agent_id == "reviewer")
        .expect("reviewer turn should be queued by handoff_to");
    assert_eq!(
        rev_turn.objective,
        "Verify concurrency safety of refresh.rs"
    );

    let entries = room.store().entries(&channel_id).unwrap();
    assert!(
        entries.iter().any(|e| {
            e.entry_type == super::ChannelEntryType::DelegationCard
                && e.text() == "Verify concurrency safety of refresh.rs"
        }),
        "handoff_to must persist a visible DelegationCard"
    );

    // 3. Clean silent pass via pass_turn
    let _ = registry
        .get("pass_turn")
        .unwrap()
        .execute(serde_json::json!({ "reason": "nothing to add" }))
        .await
        .unwrap();
    let signals = ctx.snapshot_signals();
    assert!(signals.passed);
    assert_eq!(signals.handoffs.len(), 1);
    assert!(signals.board_updated);
}

#[test]
fn parallel_read_only_batch_claiming_and_barrier_completion() {
    let (_dir, room, _) = room_with_agents();
    // Register a second read-only specialist ("analyst", sorts before "coder") alongside "reviewer".
    crate::agent_registry::create(
        room.store().storage(),
        &AgentDef {
            id: "analyst".into(),
            name: "Analyst".into(),
            tools: vec!["read_file".into(), "grep".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let CommandOutcome::ChannelCreated { channel_id } = room
        .command(ChannelCommand::CreateChannel {
            title: "Parallel Room".into(),
            agent_ids: vec!["reviewer".into(), "analyst".into(), "coder".into()],
            lead_agent_id: "reviewer".into(),
            project_id: Some("__adhoc_chat__".into()),
            idempotency_key: "parallel-room".into(),
        })
        .unwrap()
    else {
        panic!("create channel");
    };

    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id: channel_id.clone(),
            text: "@all investigate and implement".into(),
            mentions: Vec::new(),
            idempotency_key: "parallel-post".into(),
            ask_everyone: Some(true),
        })
        .unwrap()
    else {
        panic!("post");
    };

    // Reviewer and Analyst are read-only; Coder is write-capable.
    let is_ro = |id: &str| matches!(id, "reviewer" | "analyst");
    let batch1 = room.claim_next_turn_batch(&run_id, is_ro).unwrap();
    assert_eq!(
        batch1.len(),
        2,
        "adjacent read-only speakers should be claimed together in parallel"
    );
    let batch_ids: Vec<&str> = batch1.iter().map(|t| t.agent_id.as_str()).collect();
    assert!(batch_ids.contains(&"reviewer"));
    assert!(batch_ids.contains(&"analyst"));

    // Finishing only reviewer must NOT advance to coder yet while analyst is still Running.
    room.finish_speaker(&run_id, "reviewer", SpeakerOutput::reply("Reviewed"))
        .unwrap();
    let turns_mid = room.turns(&run_id).unwrap();
    let coder_mid = turns_mid.iter().find(|t| t.agent_id == "coder").unwrap();
    assert_eq!(coder_mid.status, AgentTurnStatus::Queued);

    // Finishing analyst completes the barrier and advances to coder exclusively.
    room.finish_speaker(&run_id, "analyst", SpeakerOutput::reply("Analyzed"))
        .unwrap();
    let batch2 = room.claim_next_turn_batch(&run_id, is_ro).unwrap();
    assert_eq!(batch2.len(), 1);
    assert_eq!(batch2[0].agent_id, "coder");
}

#[test]
fn indexed_store_queries_match_window_and_unread_semantics() {
    let (_dir, room, _) = room_with_agents();
    let channel_id = create_team(&room);

    for i in 1..=10 {
        let entry_type = if i % 2 == 1 {
            super::ChannelEntryType::UserPost
        } else {
            super::ChannelEntryType::AgentPost
        };
        let author = if i % 2 == 1 { "user" } else { "coder" };
        room.store()
            .append_entry(
                &channel_id,
                None,
                entry_type,
                author,
                serde_json::json!({ "text": format!("msg-{i}") }),
            )
            .unwrap();
    }

    let (window, next_before) = room.store().entries_window(&channel_id, 4).unwrap();
    assert_eq!(window.len(), 4);
    assert_eq!(window[0].text(), "msg-7");
    assert_eq!(window[3].text(), "msg-10");
    assert_eq!(next_before, Some(window[0].sequence));

    let after = room
        .store()
        .entries_after(&channel_id, window[1].sequence)
        .unwrap();
    assert_eq!(after.len(), 2);
    assert_eq!(after[0].text(), "msg-9");
    assert_eq!(after[1].text(), "msg-10");

    let (last_author, last_text) = room
        .store()
        .last_entry_preview(&channel_id)
        .unwrap()
        .unwrap();
    assert_eq!(last_author, "coder");
    assert_eq!(last_text, "msg-10");

    // 5 AgentPosts total (2,4,6,8,10); after sequence 4, there are 3 unread (6,8,10).
    let unread = room.store().unread_count(&channel_id, 4).unwrap();
    assert_eq!(unread, 3);

    let recent = room
        .store()
        .recent_dialogue_snippets(&channel_id, 3)
        .unwrap();
    assert_eq!(recent.len(), 3);
    assert_eq!(recent[0].1, "msg-8");
    assert_eq!(recent[2].1, "msg-10");
}

#[test]
fn mark_read_does_not_change_activity_timestamp_or_sidebar_order() {
    let (_dir, room, _) = room_with_agents();
    let CommandOutcome::DirectOpened {
        channel_id: coder_channel,
        ..
    } = room
        .command(ChannelCommand::EnsureDirect {
            agent_id: "coder".into(),
            project_id: "__adhoc_chat__".into(),
            idempotency_key: "dir-coder".into(),
        })
        .unwrap()
    else {
        panic!("expected DirectOpened");
    };
    let CommandOutcome::DirectOpened {
        channel_id: reviewer_channel,
        ..
    } = room
        .command(ChannelCommand::EnsureDirect {
            agent_id: "reviewer".into(),
            project_id: "__adhoc_chat__".into(),
            idempotency_key: "dir-reviewer".into(),
        })
        .unwrap()
    else {
        panic!("expected DirectOpened");
    };

    // Empty direct channels have no message activity yet (never bogus creation dates).
    let before_messages = room
        .list(ListScope {
            project_id: "__adhoc_chat__".into(),
            after_updated_at: None,
            limit: None,
        })
        .unwrap();
    assert!(
        before_messages
            .items
            .iter()
            .all(|item| item.last_activity_at.is_empty())
    );

    // Give coder an older message and reviewer a newer message.
    let coder_entry = room
        .store()
        .append_entry(
            &coder_channel,
            None,
            ChannelEntryType::AgentPost,
            "coder",
            serde_json::json!({ "text": "old reply" }),
        )
        .unwrap();
    let reviewer_entry = room
        .store()
        .append_entry(
            &reviewer_channel,
            None,
            ChannelEntryType::AgentPost,
            "reviewer",
            serde_json::json!({ "text": "fresh reply" }),
        )
        .unwrap();

    // Set deterministic distinct timestamps (and even simulate a legacy row whose
    // `agent_conversations.updated_at` was previously bumped to the future).
    {
        let db = room.store().storage().conn();
        db.execute(
            "UPDATE channel_entries SET created_at = '2026-08-26T10:00:00+00:00' WHERE id = ?1",
            rusqlite::params![coder_entry.id],
        )
        .unwrap();
        db.execute(
            "UPDATE channel_entries SET created_at = '2026-12-08T10:00:00+00:00' WHERE id = ?1",
            rusqlite::params![reviewer_entry.id],
        )
        .unwrap();
        db.execute(
            "UPDATE agent_conversations SET updated_at = '2026-08-26T10:00:00+00:00' WHERE id = ?1",
            rusqlite::params![coder_channel],
        )
        .unwrap();
    }

    let before_updated_at = room.channel(&coder_channel).unwrap().updated_at;

    // Clicking / reading the older channel must clear its unread badge WITHOUT
    // mutating `updated_at`, changing `last_activity_at`, or promoting it above reviewer.
    room.command(ChannelCommand::MarkRead {
        channel_id: coder_channel.clone(),
        sequence: coder_entry.sequence,
    })
    .unwrap();

    assert_eq!(
        room.channel(&coder_channel).unwrap().updated_at,
        before_updated_at,
        "mark_read must never mutate agent_conversations.updated_at"
    );

    let listed = room
        .list(ListScope {
            project_id: "__adhoc_chat__".into(),
            after_updated_at: None,
            limit: None,
        })
        .unwrap();
    assert_eq!(listed.items[0].channel_id, reviewer_channel);
    assert_eq!(
        listed.items[0].last_activity_at,
        "2026-12-08T10:00:00+00:00"
    );
    assert_eq!(listed.items[1].channel_id, coder_channel);
    assert_eq!(
        listed.items[1].last_activity_at,
        "2026-08-26T10:00:00+00:00"
    );
    assert_eq!(listed.items[1].unread_count, 0);
}

#[test]
fn member_roster_injects_role_prompt_fallback_and_skills() {
    let (_dir, room, _) = room_with_agents();
    for def in [
        AgentDef {
            id: "selector".into(),
            name: "选品专家".into(),
            description: "选品专家".into(), // redundant: repeats name -> should fall back to prompt!
            system_prompt: "负责筛选亚马逊高潜力类目与产品，输出 ASIN 候选列表。".into(),
            skills: vec!["amazon-research".into()],
            ..AgentDef::default()
        },
        AgentDef {
            id: "review_analyst".into(),
            name: "差评分析师".into(),
            description: String::new(), // empty -> should fall back to prompt!
            system_prompt: "收到产品链接或 ASIN 时，分析 1-3 星差评与改进点。".into(),
            skills: vec!["review-mining".into()],
            ..AgentDef::default()
        },
    ] {
        crate::agent_registry::create(room.store().storage(), &def).unwrap();
    }

    let CommandOutcome::ChannelCreated { channel_id } = room
        .command(ChannelCommand::CreateChannel {
            title: "跨境选品".into(),
            agent_ids: vec!["selector".into(), "review_analyst".into()],
            lead_agent_id: "selector".into(),
            project_id: Some("__adhoc_chat__".into()),
            idempotency_key: "roster-cards".into(),
        })
        .unwrap()
    else {
        panic!("create");
    };
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id,
            text: "帮我选个家居品类新品".into(),
            mentions: Vec::new(),
            idempotency_key: "roster-run".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };

    let projected = room.project_run(&run_id, "selector").unwrap();
    let sys = &projected.trusted_system_context;
    assert!(
        sys.contains("@选品专家 [Lead]: 负责筛选亚马逊高潜力类目")
            && sys.contains("(skills: amazon-research)"),
        "expected lead capability card from prompt + skills, got:\n{sys}"
    );
    assert!(
        sys.contains("@差评分析师 [Member]: 收到产品链接或 ASIN 时，分析 1-3 星差评")
            && sys.contains("(skills: review-mining)"),
        "expected member capability card from prompt + skills, got:\n{sys}"
    );
}

#[test]
fn direct_chat_projection_omits_channel_budget_boilerplate() {
    let (_dir, room, _) = room_with_agents();
    let CommandOutcome::DirectOpened { channel_id, .. } = room
        .command(ChannelCommand::EnsureDirect {
            agent_id: "coder".into(),
            project_id: "__adhoc_chat__".into(),
            idempotency_key: "direct-clean".into(),
        })
        .unwrap()
    else {
        panic!("direct");
    };
    let CommandOutcome::PostAccepted { run_id, .. } = room
        .command(ChannelCommand::PostMessage {
            channel_id,
            text: "你最近做了啥事情".into(),
            mentions: Vec::new(),
            idempotency_key: "direct-clean-msg".into(),
            ask_everyone: None,
        })
        .unwrap()
    else {
        panic!("post");
    };
    let projected = room.project_run(&run_id, "coder").unwrap();
    assert!(
        projected
            .trusted_system_context
            .contains("direct 1:1 conversation")
    );
    assert!(!projected.trusted_system_context.contains("Current lead:"));
    assert!(
        !projected
            .trailing_turn_context
            .contains("Budgets remaining:")
    );
    assert!(
        !projected
            .trailing_turn_context
            .contains("Current run goal:")
    );
}
