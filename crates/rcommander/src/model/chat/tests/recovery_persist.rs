//! The desktop wiring of the rolling recovery point (CHAT.2, first wiring slice).
//!
//! These tests drive the model, not the store: a first send must leave a readable record, a restart
//! must restore the draft and transcript without re-sending anything, privacy must survive, and a
//! first save that cannot be written must block the send.

use super::super::*;
use crate::model::Model;
use crate::model::privacy::PrivateEvidence;
use rc_core::chat_recovery::{
    ChatRecoveryState, ChatRecoveryStore, RECOVERY_VERSION, RecoveredLine, RecoveredTurn,
};
use rc_core::config::Settings;
use rc_core::location::Location;
use std::fs;
use std::path::PathBuf;

fn fixture() -> (tempfile::TempDir, Model) {
    let dir = tempfile::tempdir().unwrap();
    let mut model = Model::for_test(
        Settings::default(),
        Location::local(dir.path()),
        Location::local(dir.path()),
    );
    model.config_dir_override = Some(dir.path().to_path_buf());
    (dir, model)
}

fn root(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("chat-recovery")
}

#[test]
fn a_first_send_leaves_a_record_and_a_restart_restores_the_draft_and_transcript() {
    let (dir, mut model) = fixture();
    model.attach_chat_recovery_at(root(&dir));
    model
        .chat_session
        .push(Speaker::User, "an earlier question");
    model.chat_session.push(Speaker::Model, "an earlier answer");
    model.chat_session.input = "the draft that must survive".into();

    model
        .chat_recovery_prepare_send()
        .expect("the first record is written");

    let store = ChatRecoveryStore::for_profile(root(&dir));
    let state = store
        .load(&model.chat_session.conversation_id)
        .expect("a readable store")
        .expect("a record");
    assert_eq!(state.draft, "the draft that must survive");
    assert_eq!(state.lines.len(), 2);

    // A restart is a new model over the same profile.
    let (_, mut restarted) = fixture();
    restarted.config_dir_override = Some(dir.path().to_path_buf());
    restarted.attach_chat_recovery_at(root(&dir));
    assert_eq!(restarted.chat_session.input, "the draft that must survive");
    assert_eq!(
        restarted.chat_session.lines.len(),
        3,
        "two lines and a notice"
    );
    assert_eq!(restarted.chat_session.lines[0].text, "an earlier question");
    assert_eq!(
        restarted.chat_session.lines[2].speaker,
        Speaker::System,
        "the restore is stated, not silent"
    );
    assert_eq!(
        restarted.chat_session.lines[2].text,
        "ai.chat.recovery.restored"
    );
}

#[test]
fn an_unfinished_turn_comes_back_as_a_draft_and_is_never_re_sent() {
    let (dir, mut model) = fixture();
    model.attach_chat_recovery_at(root(&dir));
    let store = ChatRecoveryStore::for_profile(root(&dir));
    let state = ChatRecoveryState {
        conversation: "chat-unfinished".into(),
        lines: vec![
            RecoveredLine {
                speaker: "user".into(),
                text: "the question".into(),
                ..RecoveredLine::default()
            },
            RecoveredLine {
                speaker: "model".into(),
                text: String::new(),
                streaming: true,
                ..RecoveredLine::default()
            },
        ],
        turn: Some(RecoveredTurn {
            question: "the question".into(),
            ..RecoveredTurn::default()
        }),
        ..ChatRecoveryState::default()
    };
    store.save(state).unwrap();

    let (_, mut restarted) = fixture();
    restarted.config_dir_override = Some(dir.path().to_path_buf());
    restarted.attach_chat_recovery_at(root(&dir));
    assert_eq!(restarted.chat_session.input, "the question");
    assert!(
        !restarted.chat_is_running(),
        "restoring never starts a turn"
    );
    assert_eq!(
        restarted.chat_session.lines.last().unwrap().text,
        "ai.chat.recovery.restored_unfinished"
    );
    assert_eq!(
        restarted.chat_session.lines.len(),
        2,
        "the empty answer is dropped"
    );
}

#[test]
fn a_private_conversation_stays_private_after_a_restart() {
    let (dir, mut model) = fixture();
    model.attach_chat_recovery_at(root(&dir));
    model.chat_session.input = "private draft".into();
    model.chat_session.push(Speaker::User, "pasted text");
    let last = model.chat_session.lines.len() - 1;
    model.chat_session.lines[last].local_context = true;
    model.chat_session.privacy.note(PrivateEvidence::Clipboard);
    model.chat_recovery_prepare_send().unwrap();

    let (_, mut restarted) = fixture();
    restarted.config_dir_override = Some(dir.path().to_path_buf());
    restarted.attach_chat_recovery_at(root(&dir));
    assert!(restarted.chat_is_private());
    assert!(
        restarted
            .chat_privacy()
            .evidence()
            .any(|evidence| evidence == PrivateEvidence::Clipboard)
    );
    assert!(restarted.chat_session.lines[0].is_withheld());
}

#[test]
fn a_first_record_that_cannot_be_written_blocks_the_send() {
    let (dir, mut model) = fixture();
    // A file where the store needs a directory makes the first save impossible.
    let broken = dir.path().join("not-a-directory");
    std::fs::write(&broken, b"occupied").unwrap();
    model.attach_chat_recovery_at(broken);
    model.chat_session.input = "must not be sent".into();
    assert!(matches!(
        model.chat_send_from(None),
        CommandOutcome::Failed(_)
    ));
    assert!(
        model
            .last_error
            .as_deref()
            .unwrap_or_default()
            .contains("ai.chat.recovery.blocked"),
        "{:?}",
        model.last_error
    );
}

#[test]
fn the_periodic_save_is_throttled_but_a_forced_save_is_not() {
    let (dir, mut model) = fixture();
    model.attach_chat_recovery_at(root(&dir));
    model.chat_session.input = "draft one".into();
    let start = std::time::Instant::now();
    model.persist_chat_recovery(start, false);
    let store = ChatRecoveryStore::for_profile(root(&dir));
    let first = store
        .load(&model.chat_session.conversation_id)
        .unwrap()
        .expect("the first record");
    model.chat_session.input = "draft two".into();
    // Too soon: the save is skipped.
    model.persist_chat_recovery(start + std::time::Duration::from_millis(100), false);
    let unchanged = store
        .load(&model.chat_session.conversation_id)
        .unwrap()
        .expect("the record");
    assert_eq!(unchanged.sequence, first.sequence);
    // Forced (exit) always writes.
    model.persist_chat_recovery(start + std::time::Duration::from_millis(200), true);
    let forced = store
        .load(&model.chat_session.conversation_id)
        .unwrap()
        .expect("the record");
    assert_eq!(forced.draft, "draft two");
    assert!(forced.sequence > first.sequence);
}

#[test]
fn a_restored_record_keeps_its_conversation_identity() {
    let (dir, mut model) = fixture();
    model.attach_chat_recovery_at(root(&dir));
    model.chat_session.input = "identity".into();
    model.chat_recovery_prepare_send().unwrap();
    let id = model.chat_session.conversation_id.clone();
    assert!(!id.is_empty());
    let (_, mut restarted) = fixture();
    restarted.config_dir_override = Some(dir.path().to_path_buf());
    restarted.attach_chat_recovery_at(root(&dir));
    assert_eq!(restarted.chat_session.conversation_id, id);
    assert_eq!(RECOVERY_VERSION, 1);
}

#[test]
fn a_real_turn_is_saved_while_running_and_closed_after_it_completes() {
    let (dir, mut model, entered, gate) = super::gated_model();
    model.attach_chat_recovery_at(root(&dir));
    model.chat_session.input = "the real question".into();
    assert!(matches!(model.chat_send_from(None), CommandOutcome::Ok));
    entered
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("the provider was reached");

    let store = ChatRecoveryStore::for_profile(root(&dir));
    let running = store
        .load(&model.chat_session.conversation_id)
        .expect("a readable store")
        .expect("a record while the turn runs");
    assert_eq!(
        running.turn.as_ref().map(|turn| turn.question.as_str()),
        Some("the real question"),
        "the admitted question is in the record"
    );
    assert_eq!(running.draft, "", "the composer was cleared after sending");

    super::release(&gate);
    super::settle(&mut model);
    model.persist_chat_recovery(std::time::Instant::now(), true);
    let finished = store
        .load(&model.chat_session.conversation_id)
        .expect("a readable store")
        .expect("the finished record");
    assert!(
        finished.turn.is_none(),
        "a completed turn is not offered as unfinished"
    );
    assert!(
        finished
            .lines
            .iter()
            .any(|line| line.text.contains("stopped answer")),
        "the accepted answer is in the record: {:?}",
        finished.lines
    );
}

#[test]
fn a_clipboard_draft_keeps_its_provenance_across_a_restart() {
    let (dir, mut model) = fixture();
    model.attach_chat_recovery_at(root(&dir));
    model.chat_session.input = "imported text".into();
    model.chat_session.clipboard_draft = true;
    model.chat_recovery_prepare_send().unwrap();

    let (_, mut restarted) = fixture();
    restarted.config_dir_override = Some(dir.path().to_path_buf());
    restarted.attach_chat_recovery_at(root(&dir));
    assert_eq!(restarted.chat_session.input, "imported text");
    assert!(
        restarted.chat_session.has_clipboard_draft(),
        "a restored draft that came from the clipboard stays private through edits"
    );
}

#[test]
fn a_finished_conversation_is_not_reopened_on_every_start() {
    let (dir, mut model) = fixture();
    model.attach_chat_recovery_at(root(&dir));
    model
        .chat_session
        .push(Speaker::User, "a finished question");
    model.chat_session.push(Speaker::Model, "a finished answer");
    model.chat_recovery_prepare_send().unwrap();

    let (_, mut restarted) = fixture();
    restarted.config_dir_override = Some(dir.path().to_path_buf());
    restarted.attach_chat_recovery_at(root(&dir));
    assert!(restarted.chat_session.lines.is_empty());
    assert!(restarted.chat_session.input.is_empty());
}

#[test]
fn a_restored_partial_answer_is_named_as_unfinished() {
    let (dir, mut model) = fixture();
    model.attach_chat_recovery_at(root(&dir));
    let store = ChatRecoveryStore::for_profile(root(&dir));
    let state = ChatRecoveryState {
        conversation: "chat-partial".into(),
        lines: vec![
            RecoveredLine {
                speaker: "user".into(),
                text: "the question".into(),
                ..RecoveredLine::default()
            },
            RecoveredLine {
                speaker: "model".into(),
                text: "half an answer".into(),
                streaming: true,
                ..RecoveredLine::default()
            },
        ],
        turn: Some(RecoveredTurn {
            question: "the question".into(),
            ..RecoveredTurn::default()
        }),
        ..ChatRecoveryState::default()
    };
    store.save(state).unwrap();

    let (_, mut restarted) = fixture();
    restarted.config_dir_override = Some(dir.path().to_path_buf());
    restarted.attach_chat_recovery_at(root(&dir));
    let partial = restarted
        .chat_session
        .lines
        .iter()
        .find(|line| line.speaker == Speaker::Model)
        .expect("the partial answer is kept");
    assert_eq!(partial.text, "half an answer");
    assert!(
        !partial.streaming,
        "nothing is still streaming after a restart"
    );
    assert_eq!(
        restarted.chat_session.lines.last().unwrap().text,
        "ai.chat.recovery.restored_partial",
        "the cut-off answer is named, not presented as complete"
    );
}

#[test]
fn the_last_receipt_survives_a_restart() {
    let (dir, mut model) = fixture();
    model.attach_chat_recovery_at(root(&dir));
    model.chat_session.input = "receipt".into();
    model.chat_session.last_receipt = Some(rc_runtime::Receipt {
        request_id: "req-7".into(),
        model_id: "fixture-model".into(),
        connection_id: "local".into(),
        provider_model: "fixture:1b".into(),
        remote: false,
        reserved: 120,
        charged: Some(80),
        usage_missing: false,
        reported_tokens: Some(80),
        save_error: None,
    });
    model.chat_recovery_prepare_send().unwrap();

    let (_, mut restarted) = fixture();
    restarted.config_dir_override = Some(dir.path().to_path_buf());
    restarted.attach_chat_recovery_at(root(&dir));
    let receipt = restarted
        .chat_session
        .last_receipt
        .as_ref()
        .expect("the receipt is restored");
    assert_eq!(receipt.request_id, "req-7");
    assert_eq!(receipt.charged, Some(80));
    assert!(!receipt.remote);
}

#[test]
fn a_waiting_draft_names_its_reason_and_next_action() {
    let (dir, mut model) = fixture();
    model.attach_chat_recovery_at(root(&dir));
    model.chat_session.input = "kept draft".into();
    model.chat_recovery_prepare_send().unwrap();
    let state = ChatRecoveryStore::for_profile(root(&dir))
        .load(&model.chat_session.conversation_id)
        .unwrap()
        .expect("a record");
    let wait = state.wait.expect("a wait reason");
    assert_eq!(wait.reason, "draft");
    assert_eq!(wait.next_action, "review_draft");
}

#[test]
fn a_pending_decision_is_named_as_not_restored() {
    let (dir, mut model) = fixture();
    model.attach_chat_recovery_at(root(&dir));
    let store = ChatRecoveryStore::for_profile(root(&dir));
    let state = ChatRecoveryState {
        conversation: "chat-review".into(),
        draft: "the question".into(),
        wait: Some(rc_core::chat_recovery::RecoveredWait {
            reason: "remote_review".into(),
            next_action: "review".into(),
            ..Default::default()
        }),
        ..ChatRecoveryState::default()
    };
    store.save(state).unwrap();

    let (_, mut restarted) = fixture();
    restarted.config_dir_override = Some(dir.path().to_path_buf());
    restarted.attach_chat_recovery_at(root(&dir));
    assert_eq!(restarted.chat_session.input, "the question");
    assert_eq!(
        restarted.chat_session.lines.last().unwrap().text,
        "ai.chat.recovery.restored_decision"
    );
}

#[test]
fn an_unreadable_current_record_starts_a_new_one_instead_of_blocking() {
    let (dir, mut model) = fixture();
    model.attach_chat_recovery_at(root(&dir));
    model.chat_session.input = "first".into();
    model.chat_recovery_prepare_send().unwrap();
    let old = model.chat_session.conversation_id.clone();
    let conversation = root(&dir).join(&old);
    for entry in fs::read_dir(&conversation).unwrap().flatten() {
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            fs::write(path, b"{}").unwrap();
        }
    }

    model.chat_session.input = "second".into();
    model
        .chat_recovery_prepare_send()
        .expect("a fresh record is written");
    assert_ne!(model.chat_session.conversation_id, old);
    assert!(
        model
            .last_error
            .as_deref()
            .unwrap_or_default()
            .contains("ai.chat.recovery.unreadable_started"),
        "{:?}",
        model.last_error
    );
    let saved = ChatRecoveryStore::for_profile(root(&dir))
        .load(&model.chat_session.conversation_id)
        .unwrap()
        .expect("the new record");
    assert_eq!(saved.draft, "second");
    assert!(
        conversation.exists(),
        "the unreadable files are left for inspection"
    );
}

#[test]
fn a_broken_record_is_reported_at_startup_not_silently_ignored() {
    let (dir, mut model) = fixture();
    let broken = root(&dir).join("broken");
    fs::create_dir_all(&broken).unwrap();
    fs::write(broken.join("generation-0.json"), b"{}").unwrap();
    model.attach_chat_recovery_at(root(&dir));
    assert!(
        model
            .last_error
            .as_deref()
            .unwrap_or_default()
            .contains("ai.chat.recovery.unreadable"),
        "{:?}",
        model.last_error
    );
}

#[test]
fn a_named_snapshot_can_be_saved_restored_and_deleted() {
    let (dir, mut model) = fixture();
    model.attach_chat_recovery_at(root(&dir));
    model.chat_session.push(Speaker::User, "the saved question");
    model.chat_session.push(Speaker::Model, "the saved answer");
    model.chat_session.input = "the saved draft".into();
    let name = "Předávání – 2026";

    model
        .chat_save_recovery_snapshot(name)
        .expect("a snapshot is written");
    assert_eq!(model.chat_recovery_snapshots(), vec![name.to_string()]);
    assert!(model.chat_can_save_recovery_snapshot());

    model.chat_session.push(Speaker::User, "a later turn");
    model.chat_session.input = "a later draft".into();
    model
        .chat_restore_recovery_snapshot(name)
        .expect("the snapshot is restored");
    assert_eq!(model.chat_session.input, "the saved draft");
    assert_eq!(model.chat_session.lines[0].text, "the saved question");
    assert_eq!(model.chat_session.lines[1].text, "the saved answer");
    assert_eq!(
        model.chat_session.lines.len(),
        3,
        "the transcript and one restore notice"
    );
    assert_eq!(
        model.chat_session.lines[2].text,
        "ai.chat.recovery.snapshot_restored"
    );
    assert!(!model.chat_is_running(), "restoring never starts a turn");

    assert!(
        model
            .chat_delete_recovery_snapshot(name)
            .expect("the snapshot is deleted")
    );
    assert!(model.chat_recovery_snapshots().is_empty());
}

#[test]
fn a_snapshot_from_another_conversation_becomes_current_without_sending() {
    let (dir, mut model) = fixture();
    model.attach_chat_recovery_at(root(&dir));
    model.chat_session.push(Speaker::User, "the saved question");
    model.chat_session.input = "the saved draft".into();
    model
        .chat_save_recovery_snapshot("kept aside")
        .expect("a snapshot");
    let saved_conversation = model.chat_conversation_id().to_string();

    // A clean restart starts a new conversation; the named copy must still be reachable.
    model.chat_session.conversation_id = "chat-new".into();
    model.chat_session.lines.clear();
    model.chat_session.input = "a new draft".into();
    assert_eq!(model.chat_all_recovery_snapshots().snapshots.len(), 1);

    model
        .chat_restore_recovery_snapshot_from(&saved_conversation, "kept aside")
        .expect("the other conversation is restored");
    assert_eq!(model.chat_conversation_id(), saved_conversation);
    assert_eq!(model.chat_session.input, "the saved draft");
    assert_eq!(model.chat_session.lines[0].text, "the saved question");
    assert!(!model.chat_is_running(), "restoring never starts a turn");
}

#[test]
fn an_interrupted_tool_step_is_named_but_never_retried() {
    let (dir, mut model) = fixture();
    model.attach_chat_recovery_at(root(&dir));
    let store = ChatRecoveryStore::for_profile(root(&dir));
    let state = ChatRecoveryState {
        conversation: "chat-tool".into(),
        lines: vec![RecoveredLine {
            speaker: "user".into(),
            text: "make the file".into(),
            ..RecoveredLine::default()
        }],
        turn: Some(RecoveredTurn {
            question: "make the file".into(),
            ..RecoveredTurn::default()
        }),
        tool: Some(rc_core::chat_recovery::RecoveredToolIntent {
            label: "rcommander_builtin/create_project_text_file".into(),
            state: "requested".into(),
        }),
        ..ChatRecoveryState::default()
    };
    store.save(state).unwrap();

    let (_, mut restarted) = fixture();
    restarted.config_dir_override = Some(dir.path().to_path_buf());
    restarted.attach_chat_recovery_at(root(&dir));
    assert!(!restarted.chat_is_running());
    assert!(
        restarted
            .chat_session
            .lines
            .iter()
            .any(|line| line.text.contains("ai.chat.recovery.tool_requested")),
        "the interrupted tool step is named: {:?}",
        restarted.chat_session.lines
    );
}

#[test]
fn a_snapshot_restore_also_names_an_interrupted_tool_step() {
    let (dir, mut model) = fixture();
    model.attach_chat_recovery_at(root(&dir));
    let store = ChatRecoveryStore::for_profile(root(&dir));
    let state = ChatRecoveryState {
        conversation: "chat-tool-snapshot".into(),
        lines: vec![RecoveredLine {
            speaker: "user".into(),
            text: "make the file".into(),
            ..RecoveredLine::default()
        }],
        turn: Some(RecoveredTurn {
            question: "make the file".into(),
            ..RecoveredTurn::default()
        }),
        tool: Some(rc_core::chat_recovery::RecoveredToolIntent {
            label: "rcommander_builtin/create_project_text_file".into(),
            state: "ran".into(),
        }),
        ..ChatRecoveryState::default()
    };
    store.save_named("interrupted", state).unwrap();
    model.chat_session.conversation_id = "chat-current".into();

    model
        .chat_restore_recovery_snapshot_from("chat-tool-snapshot", "interrupted")
        .expect("the snapshot is restored");
    assert!(
        model
            .chat_session
            .lines
            .iter()
            .any(|line| line.text.contains("ai.chat.recovery.tool_ran")),
        "the tool step is named: {:?}",
        model.chat_session.lines
    );
}

#[test]
fn a_workspace_reference_is_built_from_relative_files_and_a_revision() {
    use rc_core::workspace::{Workspace, WorkspaceFile};
    let workspace = Workspace {
        label: "Report".into(),
        directory: std::path::PathBuf::from("/tmp/private-workspace"),
        files: vec![WorkspaceFile {
            original: std::path::PathBuf::from("/home/owner/private/report.txt"),
            source_canonical: None,
            copy: std::path::PathBuf::from("/tmp/private-workspace/report.txt"),
            relative: "report.txt".into(),
            original_hash: "sha256:abc".into(),
            size: 12,
        }],
        created: 1,
    };
    let reference = crate::model::agentworkspace::workspace_reference(&workspace);
    assert_eq!(reference.label, "Report");
    assert_eq!(reference.file_count, 1);
    assert_eq!(reference.files[0].relative, "report.txt");
    assert_eq!(reference.files[0].bytes, 12);
    assert_eq!(reference.revision, workspace.revision());
    assert!(!reference.files[0].relative.contains("private"));
}

#[test]
fn a_missing_workspace_is_named_on_restore_but_not_reopened() {
    let (dir, mut model) = fixture();
    model.attach_chat_recovery_at(root(&dir));
    let store = ChatRecoveryStore::for_profile(root(&dir));
    let state = ChatRecoveryState {
        conversation: "chat-workspace".into(),
        turn: Some(RecoveredTurn {
            question: "read it".into(),
            ..RecoveredTurn::default()
        }),
        workspace: Some(rc_core::chat_recovery::RecoveredWorkspace {
            label: "Report".into(),
            revision: "abc123".into(),
            file_count: 1,
            files: Vec::new(),
        }),
        ..ChatRecoveryState::default()
    };
    store.save(state).unwrap();

    let (_, mut restarted) = fixture();
    restarted.config_dir_override = Some(dir.path().to_path_buf());
    restarted.attach_chat_recovery_at(root(&dir));
    assert!(!restarted.has_workspace(), "nothing was reopened");
    assert!(
        restarted
            .chat_session
            .lines
            .iter()
            .any(|line| line.text.contains("ai.chat.recovery.workspace_missing")),
        "the missing workspace is named: {:?}",
        restarted.chat_session.lines
    );
}

#[test]
fn a_waiting_handover_request_is_saved_and_restored_without_auto_resend() {
    use crate::model::chat_recovery::{Attempt, ChatRecovery, RecoveryStage};
    use crate::model::local_service::PendingRestart;
    let (dir, mut model) = fixture();
    model.attach_chat_recovery_at(root(&dir));
    let binding = rc_core::generation::GenerationBinding::new(
        None,
        "ollama",
        "http://127.0.0.1:11434",
        "tiny:1b",
    )
    .unwrap();
    let attempt = Attempt {
        model: "tiny".into(),
        connection: "default".into(),
        engine: "Ollama",
        local: true,
        binding: Some(binding.clone()),
    };
    let mut request = PendingRestart::new("default", "Frozen handover question");
    request.binding = Some(binding);
    request.selection = crate::model::chat_recovery::ModelSelection::Automatic;
    model.chat_recovery = Some(ChatRecovery {
        request,
        preferred: attempt.clone(),
        current: attempt,
        stage: RecoveryStage::Unavailable,
        evidence: Some("waiting for another route".into()),
        steps: Vec::new(),
        alternatives: Vec::new(),
        resumed_once: false,
    });
    model.chat_session.input.clear();
    model.persist_chat_recovery(std::time::Instant::now(), true);

    let store = ChatRecoveryStore::for_profile(root(&dir));
    let state = store
        .load(&model.chat_session.conversation_id)
        .unwrap()
        .expect("the waiting request was saved");
    assert_eq!(
        state.turn.as_ref().unwrap().question,
        "Frozen handover question"
    );
    assert_eq!(state.wait.as_ref().unwrap().reason, "route_wait");

    let (_, mut restarted) = fixture();
    restarted.config_dir_override = Some(dir.path().to_path_buf());
    restarted.attach_chat_recovery_at(root(&dir));
    assert_eq!(restarted.chat_session.input, "Frozen handover question");
    assert!(
        restarted.chat_recovery().is_none(),
        "a restart restores the pending text, never a live recovery or grant"
    );
    assert!(!restarted.chat_is_running());
}
