use crate::agent_registry::{AgentDef, assemble_projected_request};
use crate::memory::storage::Storage;
use crate::types::{Message, Role};

use super::{
    ChannelEntryType, ChannelRunMode, ChannelStore, ClassifiedIntent, CreateChannel, PriorSpeaker,
    USER_AUTHOR, coordinate_with, project, resolve_run_mode, sequential_review_orchestration,
    speaker_assignment, speaker_plan,
};

fn store_with_coder_and_debugger() -> (tempfile::TempDir, ChannelStore) {
    let directory = tempfile::tempdir().expect("tempdir");
    let storage =
        Storage::new(directory.path().join("test.db").to_str().expect("path")).expect("storage");
    for (id, name, prompt) in [
        ("coder", "Coder", "You implement in the shared workspace."),
        ("debugger", "Debugger", "You are very good debugger."),
    ] {
        crate::agent_registry::create(
            &storage,
            &AgentDef {
                id: id.into(),
                name: name.into(),
                system_prompt: prompt.into(),
                ..AgentDef::default()
            },
        )
        .expect("agent");
    }
    (directory, ChannelStore::new(storage))
}

fn team_with_coder_post(store: &ChannelStore) -> (String, String) {
    let channel = store
        .create(CreateChannel {
            title: "pandas lab".into(),
            project_id: "__adhoc_chat__".into(),
            agent_ids: vec!["coder".into(), "debugger".into()],
            lead_agent_id: "coder".into(),
        })
        .expect("team");
    store
        .update(
            &channel.id,
            None,
            Some("Share the workspace. Verify before claiming success."),
        )
        .expect("instructions");
    let request = "同志们，给我搞一个 pandas 生成简单 df";
    store
        .append_entry(
            &channel.id,
            None,
            ChannelEntryType::UserPost,
            USER_AUTHOR,
            serde_json::json!({ "text": request }),
        )
        .unwrap();
    let run = store.start_run(&channel.id, "coder", request).unwrap();
    store
        .append_entry(
            &channel.id,
            Some(&run.id),
            ChannelEntryType::AgentPost,
            "coder",
            serde_json::json!({
                "text": "Created pandas_demo.py and ran it.",
                "success": true,
                "artifacts": ["pandas_demo.py"]
            }),
        )
        .unwrap();
    (channel.id, run.id)
}

#[test]
fn projected_system_context_reaches_provider() {
    let (_directory, store) = store_with_coder_and_debugger();
    let (channel_id, run_id) = team_with_coder_post(&store);
    let channel = store.get(&channel_id).unwrap();
    let run = store.run(&run_id).unwrap();
    let entries = store.entries(&channel_id).unwrap();
    let debugger = project(
        &channel,
        &run,
        "debugger",
        &entries,
        &run.goal,
        None,
        Vec::new(),
        "/tmp/channels/pandas-lab/workspace",
        "rw",
    );
    let projected = debugger.to_projected_input();
    assert!(
        !projected
            .history
            .iter()
            .any(|message| message.role == Role::System),
        "trusted Channel context must not sit in history"
    );

    let dropped = assemble_projected_request("You are very good debugger.", None, None, {
        let mut messages = vec![Message::system(&projected.trusted_system_context)];
        messages.extend(projected.history.clone());
        messages
    });
    assert!(
        !dropped
            .system_prompt
            .contains("/tmp/channels/pandas-lab/workspace"),
        "history system messages must stay dropped"
    );

    let assembled = assemble_projected_request(
        "You are very good debugger.",
        Some(&projected.trusted_system_context),
        None,
        projected.history.clone(),
    );
    let prompt = assembled.system_prompt;
    assert!(prompt.contains("You are very good debugger."));
    assert!(prompt.contains("pandas lab"));
    assert!(prompt.contains("coder"));
    assert!(prompt.contains("debugger"));
    assert!(prompt.contains("Share the workspace. Verify before claiming success."));
    assert!(prompt.contains("/tmp/channels/pandas-lab/workspace"));
    assert!(
        projected.trailing_turn_context.contains(&run.goal),
        "dynamic run goal belongs in trailing_turn_context for KV-cache stability"
    );
    assert!(prompt.contains("Follow the assignment for this turn"));
    assert!(
        !assembled
            .history
            .iter()
            .any(|message| message.role == Role::System)
    );
}

#[test]
fn second_speaker_sees_first_speaker_post() {
    let (_directory, store) = store_with_coder_and_debugger();
    let (channel_id, run_id) = team_with_coder_post(&store);
    let projected = project(
        &store.get(&channel_id).unwrap(),
        &store.run(&run_id).unwrap(),
        "debugger",
        &store.entries(&channel_id).unwrap(),
        "同志们，给我搞一个 pandas 生成简单 df",
        None,
        Vec::new(),
        "/tmp/ws",
        "rw",
    )
    .to_projected_input();
    assert!(projected.history.iter().any(|message| {
        message.role == Role::User
            && message.content.as_deref().is_some_and(|text| {
                text.contains("Agent coder:") && text.contains("pandas_demo.py")
            })
    }));
}

#[test]
fn all_channel_turns_share_workspace() {
    let (_directory, store) = store_with_coder_and_debugger();
    let (channel_id, run_id) = team_with_coder_post(&store);
    let channel = store.get(&channel_id).unwrap();
    let run = store.run(&run_id).unwrap();
    let entries = store.entries(&channel_id).unwrap();
    let workspace = "/tmp/shared-channel/workspace";
    let coder = project(
        &channel,
        &run,
        "coder",
        &entries,
        &run.goal,
        None,
        Vec::new(),
        workspace,
        "rw",
    )
    .to_projected_input();
    let debugger = project(
        &channel,
        &run,
        "debugger",
        &entries,
        &run.goal,
        None,
        Vec::new(),
        workspace,
        "rw",
    )
    .to_projected_input();
    assert_eq!(coder.workspace_path, debugger.workspace_path);
    assert_eq!(coder.workspace_path, workspace);
}

#[test]
fn other_agent_post_is_not_assistant_history() {
    let (_directory, store) = store_with_coder_and_debugger();
    let (channel_id, run_id) = team_with_coder_post(&store);
    let projected = project(
        &store.get(&channel_id).unwrap(),
        &store.run(&run_id).unwrap(),
        "debugger",
        &store.entries(&channel_id).unwrap(),
        "同志们，给我搞一个 pandas 生成简单 df",
        None,
        Vec::new(),
        "/tmp/ws",
        "rw",
    )
    .to_projected_input();
    let assistant: Vec<_> = projected
        .history
        .iter()
        .filter(|message| message.role == Role::Assistant)
        .collect();
    assert!(assistant.is_empty());
}

#[test]
fn debugger_receives_review_assignment_not_original_assignment() {
    let (_directory, store) = store_with_coder_and_debugger();
    let mut channel = store
        .create(CreateChannel {
            title: "pandas lab".into(),
            project_id: "__adhoc_chat__".into(),
            agent_ids: vec!["coder".into(), "debugger".into()],
            lead_agent_id: "coder".into(),
        })
        .unwrap();
    channel.instructions = "work then review".into();
    let plan = speaker_plan(&channel, &[]).unwrap();
    let mode = resolve_run_mode(&channel, &plan);
    assert_eq!(mode, ChannelRunMode::WorkThenReview);
    let request = "同志们，给我搞一个 pandas 生成简单 df";
    let coder = speaker_assignment(mode, "coder", 0, request, &[], &[]);
    assert!(coder.objective.contains("Implement the user's request"));
    assert!(coder.objective.contains(request));
    let debugger = speaker_assignment(
        mode,
        "debugger",
        1,
        request,
        &[PriorSpeaker {
            agent_id: "coder".into(),
            name: "Coder".into(),
            status: "completed".into(),
        }],
        &["pandas_demo.py".into()],
    );
    assert!(
        debugger
            .objective
            .contains("Do not redo the user's original task")
    );
    assert!(debugger.objective.contains("pandas_demo.py"));
    assert!(!debugger.objective.starts_with(request));
    assert_eq!(debugger.depends_on, ["coder"]);
}

#[test]
fn valid_coder_result_allows_debugger_to_pass() {
    let assignment = speaker_assignment(
        ChannelRunMode::WorkThenReview,
        "debugger",
        1,
        "build a dataframe",
        &[PriorSpeaker {
            agent_id: "coder".into(),
            name: "Coder".into(),
            status: "completed".into(),
        }],
        &["pandas_demo.py".into()],
    );
    assert!(assignment.objective.contains("NO_REPLY"));
    let orchestration = sequential_review_orchestration(
        "Debugger",
        1,
        true,
        &[PriorSpeaker {
            agent_id: "coder".into(),
            name: "Coder".into(),
            status: "completed".into(),
        }],
        &["pandas_demo.py".into()],
        &["Coder".into(), "Debugger".into()],
    );
    assert!(orchestration.contains("NO_REPLY"));
    assert!(orchestration.contains("Do not redo the original task"));
    assert!(orchestration.contains("@Coder"));
    assert!(orchestration.contains("@Debugger"));
}

#[test]
fn broken_coder_result_produces_debugger_finding() {
    let assignment = speaker_assignment(
        ChannelRunMode::WorkThenReview,
        "debugger",
        1,
        "build a dataframe",
        &[PriorSpeaker {
            agent_id: "coder".into(),
            name: "Coder".into(),
            status: "completed".into(),
        }],
        &["pandas_demo.py".into()],
    );
    assert!(assignment.objective.contains("report only concrete issues"));
    assert!(assignment.objective.contains("Never invent command output"));
}

#[test]
fn artifact_paths_are_attached_to_next_turn() {
    let (_directory, store) = store_with_coder_and_debugger();
    let (channel_id, run_id) = team_with_coder_post(&store);
    let projected = project(
        &store.get(&channel_id).unwrap(),
        &store.run(&run_id).unwrap(),
        "debugger",
        &store.entries(&channel_id).unwrap(),
        "同志们，给我搞一个 pandas 生成简单 df",
        None,
        Vec::new(),
        "/tmp/ws",
        "rw",
    )
    .to_projected_input();
    assert_eq!(projected.artifacts, ["pandas_demo.py"]);
    assert!(
        projected.trailing_turn_context.contains("pandas_demo.py"),
        "artifacts should live in dynamic trailing context to protect system KV-cache: {}",
        projected.trailing_turn_context
    );
    assert!(
        !projected.trusted_system_context.contains("messages,")
            && !projected.trusted_system_context.contains("pandas_demo.py"),
        "static system context must stay free of volatile turn budgets/artifacts: {}",
        projected.trusted_system_context
    );
}

#[test]
fn direct_channel_keeps_the_original_user_request() {
    let (_directory, store) = store_with_coder_and_debugger();
    let channel = store
        .create_direct("coder", "__adhoc_chat__")
        .expect("direct");
    let plan = speaker_plan(&channel, &[]).unwrap();
    assert_eq!(plan.mode, ChannelRunMode::SingleOwner);
    assert_eq!(
        resolve_run_mode(&channel, &plan),
        ChannelRunMode::SingleOwner
    );
    let assignment = speaker_assignment(
        ChannelRunMode::SingleOwner,
        "coder",
        0,
        "who are you",
        &[],
        &[],
    );
    assert_eq!(assignment.objective, "who are you");
}

#[test]
fn discussion_mode_keeps_group_chat_assignments() {
    let (_directory, store) = store_with_coder_and_debugger();
    let mut channel = store
        .create(CreateChannel {
            title: "standup".into(),
            project_id: "__adhoc_chat__".into(),
            agent_ids: vec!["coder".into(), "debugger".into()],
            lead_agent_id: "coder".into(),
        })
        .unwrap();
    channel.instructions = "This is a discussion room.".into();
    let plan = speaker_plan(&channel, &[]).unwrap();
    assert!(plan.optional_reply);
    assert_eq!(
        resolve_run_mode(&channel, &plan),
        ChannelRunMode::Discussion
    );
    let request = "what can we do";
    let debugger = speaker_assignment(
        ChannelRunMode::Discussion,
        "debugger",
        1,
        request,
        &[PriorSpeaker {
            agent_id: "coder".into(),
            name: "Coder".into(),
            status: "completed".into(),
        }],
        &[],
    );
    assert_eq!(debugger.objective, request);
}

#[test]
fn unaddressed_team_defaults_to_lead_even_with_reviewer() {
    let (_directory, store) = store_with_coder_and_debugger();
    let channel = store
        .create(CreateChannel {
            title: "pandas lab".into(),
            project_id: "__adhoc_chat__".into(),
            agent_ids: vec!["coder".into(), "debugger".into()],
            lead_agent_id: "coder".into(),
        })
        .unwrap();
    let plan = speaker_plan(&channel, &[]).unwrap();
    assert_eq!(plan.agent_ids, ["coder"]);
    assert_eq!(plan.mode, ChannelRunMode::SingleOwner);
}

#[test]
fn two_implementers_without_a_reviewer_use_single_owner() {
    let directory = tempfile::tempdir().expect("tempdir");
    let storage =
        Storage::new(directory.path().join("test.db").to_str().expect("path")).expect("storage");
    for (id, name) in [("coder", "Coder"), ("writer", "Writer")] {
        crate::agent_registry::create(
            &storage,
            &AgentDef {
                id: id.into(),
                name: name.into(),
                system_prompt: "You implement software.".into(),
                ..AgentDef::default()
            },
        )
        .expect("agent");
    }
    let store = ChannelStore::new(storage);
    let channel = store
        .create(CreateChannel {
            title: "pair".into(),
            project_id: "__adhoc_chat__".into(),
            agent_ids: vec!["coder".into(), "writer".into()],
            lead_agent_id: "coder".into(),
        })
        .unwrap();
    let plan = speaker_plan(&channel, &[]).unwrap();
    assert_eq!(plan.agent_ids, ["coder"]);
    assert_eq!(plan.mode, ChannelRunMode::SingleOwner);
}

#[test]
fn classifier_discussion_keeps_group_chat_assignments() {
    let (_directory, store) = store_with_coder_and_debugger();
    let channel = store
        .create(CreateChannel {
            title: "pandas lab".into(),
            project_id: "__adhoc_chat__".into(),
            agent_ids: vec!["coder".into(), "debugger".into()],
            lead_agent_id: "coder".into(),
        })
        .unwrap();
    let profiles = crate::channel::MemberProfile::from_channel(&channel);
    let classifier = super::coordinate::FixedIntentClassifier {
        intent: ClassifiedIntent {
            mode: ChannelRunMode::Discussion,
            agent_ids: vec!["coder".into(), "debugger".into()],
            optional_reply: Some(true),
        },
    };
    let decision = coordinate_with(
        crate::channel::CoordinationInput {
            channel: &channel,
            user_text: "how does this plan look",
            mentioned_agent_ids: &[],
            members: &profiles,
        },
        Some(&classifier),
    );
    assert_eq!(decision.plan.mode, ChannelRunMode::Discussion);
    assert!(decision.plan.optional_reply);
    assert_eq!(decision.plan.agent_ids, ["coder", "debugger"]);
    assert_eq!(
        resolve_run_mode(&channel, &decision.plan),
        ChannelRunMode::Discussion
    );
}

#[test]
fn classifier_required_discussion_does_not_review_the_original_task() {
    let (_directory, store) = store_with_coder_and_debugger();
    let channel = store
        .create(CreateChannel {
            title: "intro".into(),
            project_id: "__adhoc_chat__".into(),
            agent_ids: vec!["coder".into(), "debugger".into()],
            lead_agent_id: "coder".into(),
        })
        .unwrap();
    let request = "please each say who you are";
    let profiles = crate::channel::MemberProfile::from_channel(&channel);
    let classifier = super::coordinate::FixedIntentClassifier {
        intent: ClassifiedIntent {
            mode: ChannelRunMode::Discussion,
            agent_ids: vec!["coder".into(), "debugger".into()],
            optional_reply: Some(false),
        },
    };
    let decision = coordinate_with(
        crate::channel::CoordinationInput {
            channel: &channel,
            user_text: request,
            mentioned_agent_ids: &[],
            members: &profiles,
        },
        Some(&classifier),
    );
    assert_eq!(decision.plan.mode, ChannelRunMode::Discussion);
    assert!(!decision.plan.optional_reply);
    let debugger = speaker_assignment(
        resolve_run_mode(&channel, &decision.plan),
        "debugger",
        1,
        request,
        &[PriorSpeaker {
            agent_id: "coder".into(),
            name: "Coder".into(),
            status: "completed".into(),
        }],
        &[],
    );
    assert_eq!(debugger.objective, request);
    assert!(!debugger.objective.contains("NO_REPLY"));
}

#[test]
fn classifier_can_require_every_current_member() {
    let directory = tempfile::tempdir().expect("tempdir");
    let storage =
        Storage::new(directory.path().join("test.db").to_str().expect("path")).expect("storage");
    for (id, name, prompt) in [
        ("coder", "Coder", "You implement in the shared workspace."),
        ("debugger", "Debugger", "You are very good debugger."),
        ("reviewer", "Reviewer", "You verify other agents' work."),
    ] {
        crate::agent_registry::create(
            &storage,
            &AgentDef {
                id: id.into(),
                name: name.into(),
                system_prompt: prompt.into(),
                ..AgentDef::default()
            },
        )
        .expect("agent");
    }
    let store = ChannelStore::new(storage);
    let channel = store
        .create(CreateChannel {
            title: "intro".into(),
            project_id: "__adhoc_chat__".into(),
            agent_ids: vec!["coder".into(), "debugger".into(), "reviewer".into()],
            lead_agent_id: "coder".into(),
        })
        .unwrap();
    let profiles = crate::channel::MemberProfile::from_channel(&channel);
    let classifier = super::coordinate::FixedIntentClassifier {
        intent: ClassifiedIntent {
            mode: ChannelRunMode::Discussion,
            agent_ids: vec!["coder".into(), "debugger".into(), "reviewer".into()],
            optional_reply: Some(false),
        },
    };
    let decision = coordinate_with(
        crate::channel::CoordinationInput {
            channel: &channel,
            user_text: "the other two should speak too",
            mentioned_agent_ids: &[],
            members: &profiles,
        },
        Some(&classifier),
    );
    assert_eq!(decision.plan.mode, ChannelRunMode::Discussion);
    assert!(!decision.plan.optional_reply);
    assert_eq!(decision.plan.agent_ids, ["coder", "debugger", "reviewer"]);
}
