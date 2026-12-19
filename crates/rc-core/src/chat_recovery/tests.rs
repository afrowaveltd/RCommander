//! The recovery store's crash boundaries, exercised without a desktop or a provider.

use super::*;
use std::fs;

fn state(conversation: &str, draft: &str) -> ChatRecoveryState {
    ChatRecoveryState {
        conversation: conversation.into(),
        draft: draft.into(),
        model: "fixture:1b".into(),
        lines: vec![
            RecoveredLine {
                speaker: "user".into(),
                text: "the question".into(),
                ..RecoveredLine::default()
            },
            RecoveredLine {
                speaker: "model".into(),
                text: "the accepted answer".into(),
                ..RecoveredLine::default()
            },
        ],
        confirmed_lines: 2,
        ..ChatRecoveryState::default()
    }
}

/// The slot holding the generation whose draft is `draft`.
fn slot_with_draft(dir: &Path, draft: &str) -> PathBuf {
    slots(dir)
        .into_iter()
        .find(|path| {
            let value: serde_json::Value =
                serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            value["state"]["draft"] == draft
        })
        .unwrap_or_else(|| panic!("no generation with draft {draft:?}"))
}

fn slots(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .expect("the conversation directory")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
                && path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("generation-"))
        })
        .collect();
    files.sort();
    files
}

#[test]
fn a_save_is_read_back_with_a_monotonic_sequence() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    let stored = store.save(state("chat-1", "draft")).unwrap();
    assert_eq!(stored.sequence, 1);
    assert_eq!(stored.version, RECOVERY_VERSION);
    assert!(stored.saved_at > 0);
    let loaded = store.load("chat-1").unwrap().expect("a record");
    assert_eq!(loaded, stored);
}

#[test]
fn fifty_saves_leave_one_generation_and_two_named_snapshots() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    let first = store.save(state("chat-1", "before")).unwrap();
    store
        .save_named("before", first.clone())
        .expect("the first snapshot");
    let mut last = first;
    for index in 1..=50 {
        last = store
            .save(state("chat-1", &format!("draft {index}")))
            .unwrap();
    }
    store
        .save_named("after", last.clone())
        .expect("the snapshot");
    assert_eq!(last.sequence, 51, "snapshots do not advance the sequence");
    let conversation = dir.path().join("chat-1");
    assert_eq!(slots(&conversation).len(), 1, "exactly one generation");
    assert_eq!(store.list_named("chat-1").unwrap(), ["after", "before"]);
    assert_eq!(
        store.load_named("chat-1", "before").unwrap().unwrap().draft,
        "before"
    );
    assert_eq!(
        store.load_named("chat-1", "after").unwrap().unwrap().draft,
        "draft 50"
    );
    // A restart is a new store over the same directory.
    let reopened = ChatRecoveryStore::new(dir.path());
    let restored = reopened
        .load("chat-1")
        .unwrap()
        .expect("the last generation");
    assert_eq!(restored.sequence, 51);
    assert_eq!(restored.draft, "draft 50");
    assert!(reopened.delete_named("chat-1", "before").unwrap());
    assert_eq!(reopened.list_named("chat-1").unwrap(), ["after"]);
    assert!(
        reopened.load_named("chat-1", "after").unwrap().is_some(),
        "the rolling save never collected an independent snapshot"
    );
}

#[test]
fn a_crash_between_stage_and_reclaim_keeps_the_newer_generation_and_reconciles_it() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    store.save(state("chat-1", "first")).unwrap();
    let staged = store.stage_without_reclaim("chat-1", state("chat-1", "second"));
    assert_eq!(staged.sequence, 2);
    assert_eq!(
        slots(&dir.path().join("chat-1")).len(),
        2,
        "a crash leaves both"
    );
    let loaded = store.load("chat-1").unwrap().expect("the newer generation");
    assert_eq!(loaded.draft, "second");
    assert_eq!(
        slots(&dir.path().join("chat-1")).len(),
        1,
        "load reconciles"
    );
}

#[test]
fn an_unreadable_candidate_never_replaces_the_readable_one() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    store.save(state("chat-1", "first")).unwrap();
    store.stage_without_reclaim("chat-1", state("chat-1", "second"));
    let conversation = dir.path().join("chat-1");
    let target = slot_with_draft(&conversation, "second");
    fs::write(&target, b"not a recovery record").unwrap();
    let loaded = store
        .load("chat-1")
        .unwrap()
        .expect("the readable generation");
    assert_eq!(loaded.draft, "first");
    // The invalid candidate is gone; the next save can use either slot.
    assert_eq!(store.save(state("chat-1", "third")).unwrap().sequence, 2);
}

#[test]
fn two_unreadable_generations_are_reported_not_guessed() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    store.save(state("chat-1", "first")).unwrap();
    store.stage_without_reclaim("chat-1", state("chat-1", "second"));
    let conversation = dir.path().join("chat-1");
    for slot in slots(&conversation) {
        fs::write(slot, b"{}").unwrap();
    }
    assert!(matches!(
        store.load("chat-1"),
        Err(RecoveryError::Unrecoverable(_))
    ));
}

#[test]
fn a_failed_write_leaves_the_previous_generation() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    let first = store.save(state("chat-1", "first")).unwrap();
    store.fail_next_write();
    let error = store.save(state("chat-1", "second")).unwrap_err();
    assert!(matches!(error, RecoveryError::Io(_)), "{error}");
    assert_eq!(store.load("chat-1").unwrap().unwrap(), first);
    // The injected failure is one-shot, so the next real save works.
    assert_eq!(store.save(state("chat-1", "third")).unwrap().sequence, 2);
}

#[test]
fn a_tampered_field_is_rejected_and_the_older_generation_is_used() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    store.save(state("chat-1", "first")).unwrap();
    store.stage_without_reclaim("chat-1", state("chat-1", "second"));
    let conversation = dir.path().join("chat-1");
    let target = slot_with_draft(&conversation, "second");
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
    value["state"]["draft"] = serde_json::json!("tampered");
    fs::write(&target, serde_json::to_vec(&value).unwrap()).unwrap();
    let loaded = store.load("chat-1").unwrap().expect("the older generation");
    assert_eq!(
        loaded.draft, "first",
        "a changed field fails the checksum, so the valid generation wins"
    );
}

#[test]
fn a_foreign_record_in_one_slot_is_ignored_when_the_other_is_readable() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    store.save(state("chat-1", "mine")).unwrap();
    let other = ChatRecoveryStore::new(dir.path().join("other"));
    other.save(state("chat-2", "theirs")).unwrap();
    let foreign = fs::read(dir.path().join("other/chat-2").join(SLOTS[0])).unwrap();
    let conversation = dir.path().join("chat-1");
    let active = slots(&conversation)[0].clone();
    let target = if active.ends_with(SLOTS[0]) {
        conversation.join(SLOTS[1])
    } else {
        conversation.join(SLOTS[0])
    };
    fs::write(target, foreign).unwrap();
    let loaded = store.load("chat-1").unwrap().expect("the own record");
    assert_eq!(loaded.draft, "mine");
}

#[test]
fn invalid_names_are_refused_before_any_path_is_joined() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    for name in [
        "",
        "../escape",
        "a/b",
        "a\\b",
        ".",
        "..",
        "name.",
        " leading",
        "trailing ",
        "a:b",
        "CON",
        "com1.txt",
        &"x".repeat(MAX_NAME_BYTES + 1),
    ] {
        assert!(
            matches!(store.load(name), Err(RecoveryError::InvalidName(_))),
            "{name:?}"
        );
        let mut invalid = state("chat-1", "x");
        invalid.conversation = name.into();
        assert!(
            matches!(store.save(invalid), Err(RecoveryError::InvalidName(_))),
            "{name:?}"
        );
    }
}

#[test]
fn a_tampered_snapshot_is_refused_rather_than_treated_as_missing() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    let point = store.save(state("chat-1", "kept")).unwrap();
    store.save_named("before", point).unwrap();
    let path = dir.path().join("chat-1/snapshots/before.json");
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    value["state"]["draft"] = serde_json::json!("changed");
    fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(matches!(
        store.load_named("chat-1", "before"),
        Err(RecoveryError::Invalid(_))
    ));
}

#[test]
fn the_privacy_codes_travel_with_the_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    let mut record = state("chat-1", "");
    record.lines[0].local_context = true;
    record.privacy = vec!["local_file".into(), "clipboard".into()];
    let stored = store.save(record).unwrap();
    assert_eq!(
        store.load("chat-1").unwrap().unwrap().privacy,
        stored.privacy
    );
}

#[test]
fn the_newest_conversation_is_offered_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    store.save(state("older", "old")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    store.save(state("newer", "new")).unwrap();
    let reopened = ChatRecoveryStore::new(dir.path());
    let latest = reopened.latest().unwrap().newest.expect("a record");
    assert_eq!(latest.conversation, "newer");
    assert_eq!(latest.draft, "new");
}

#[test]
fn a_record_is_stamped_with_the_profile_owner() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::with_owner(dir.path(), "profile-a");
    let stored = store.save(state("chat-1", "mine")).unwrap();
    assert_eq!(stored.owner, "profile-a");
    // A second store over the same profile reads it.
    assert_eq!(
        ChatRecoveryStore::with_owner(dir.path(), "profile-a")
            .load("chat-1")
            .unwrap()
            .unwrap()
            .draft,
        "mine"
    );
    // Another profile is refused, not silently restored.
    let other = ChatRecoveryStore::with_owner(dir.path(), "profile-b");
    assert!(matches!(
        other.load("chat-1"),
        Err(RecoveryError::Unrecoverable(_))
    ));
}

#[test]
fn the_profile_owner_is_stable_and_separates_profiles() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let a = ChatRecoveryStore::for_profile(first.path());
    let a_again = ChatRecoveryStore::for_profile(first.path());
    let b = ChatRecoveryStore::for_profile(second.path());
    let stored = a.save(state("chat-1", "x")).unwrap();
    assert_eq!(
        stored.owner,
        a_again.save(state("chat-1", "x")).unwrap().owner
    );
    assert_ne!(stored.owner, b.save(state("chat-2", "y")).unwrap().owner);
    assert!(stored.owner.starts_with("profile-"));
    assert_eq!(stored.owner.len(), "profile-".len() + 16);
}

#[test]
fn an_unreadable_conversation_is_reported_not_silently_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    store.save(state("good", "kept")).unwrap();
    let broken = dir.path().join("broken");
    fs::create_dir_all(&broken).unwrap();
    for slot in SLOTS {
        fs::write(broken.join(slot), b"{}").unwrap();
    }
    let report = store.latest().unwrap();
    assert_eq!(report.newest.unwrap().draft, "kept");
    assert_eq!(report.unreadable, ["broken"]);
}

#[test]
fn old_finished_records_are_removed_but_the_newest_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    let mut saved = Vec::new();
    for name in ["c1", "c2", "c3", "c4", "c5"] {
        let state = store.save(state(name, "")).unwrap();
        saved.push((name.to_string(), state.saved_at));
    }
    // The store stamps each save from the wall clock, so two saves may land in different
    // seconds. Keep the expected order derived from the records rather than from the names.
    saved.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    let mut expected: Vec<String> = saved.into_iter().skip(2).map(|(name, _)| name).collect();
    expected.sort();

    let now = chrono::Utc::now().timestamp() + 200 * 86_400;
    let report = store
        .prune(
            RetentionPolicy {
                max_age_days: 90,
                keep_newest: 2,
            },
            now,
        )
        .unwrap();
    let mut removed = report.removed.clone();
    removed.sort();
    assert_eq!(removed, expected);
    assert_eq!(
        std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .count(),
        2
    );
}

#[test]
fn drafts_named_snapshots_and_unreadable_records_are_never_collected() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    store.save(state("draft", "a draft")).unwrap();
    let named = store.save(state("named", "")).unwrap();
    store.save_named("keep", named).unwrap();
    store.save(state("old", "")).unwrap();
    let broken = dir.path().join("broken");
    fs::create_dir_all(&broken).unwrap();
    fs::write(broken.join(SLOTS[0]), b"{}").unwrap();

    let now = chrono::Utc::now().timestamp() + 1_000 * 86_400;
    let report = store
        .prune(
            RetentionPolicy {
                max_age_days: 90,
                keep_newest: 0,
            },
            now,
        )
        .unwrap();
    assert_eq!(report.removed, ["old"]);
    assert_eq!(report.kept_unfinished, ["draft"]);
    assert_eq!(report.kept_named, ["named"]);
    for name in ["draft", "named", "broken"] {
        assert!(dir.path().join(name).exists(), "{name} is left in place");
    }
}

#[test]
fn a_zero_age_disables_automatic_collection() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    store.save(state("old", "")).unwrap();
    let now = chrono::Utc::now().timestamp() + 10_000 * 86_400;
    let report = store
        .prune(
            RetentionPolicy {
                max_age_days: 0,
                keep_newest: 0,
            },
            now,
        )
        .unwrap();
    assert!(report.removed.is_empty());
    assert!(dir.path().join("old").exists());
}

#[test]
fn two_stores_over_one_profile_serialize_their_saves() {
    let dir = tempfile::tempdir().unwrap();
    let first = ChatRecoveryStore::new(dir.path());
    let second = ChatRecoveryStore::new(dir.path());
    let a = std::thread::spawn(move || {
        for index in 0..10 {
            first
                .save(state("shared", &format!("a{index}")))
                .expect("store A saves");
        }
    });
    let b = std::thread::spawn(move || {
        for index in 0..10 {
            second
                .save(state("shared", &format!("b{index}")))
                .expect("store B saves");
        }
    });
    a.join().unwrap();
    b.join().unwrap();
    let reopened = ChatRecoveryStore::new(dir.path());
    let final_state = reopened.load("shared").unwrap().expect("a record");
    assert_eq!(final_state.sequence, 20, "no generation was lost");
    let conversation = dir.path().join("shared");
    assert_eq!(slots(&conversation).len(), 1, "one readable generation");
}

#[test]
fn a_held_operation_lock_is_reported_as_busy() {
    let dir = tempfile::tempdir().unwrap();
    let holder = ChatRecoveryStore::new(dir.path());
    let contender = ChatRecoveryStore::new(dir.path());
    let held = holder.acquire_lock().expect("the first lock");
    let error = contender
        .save(state("shared", "blocked"))
        .expect_err("a held lock is not ignored");
    assert!(matches!(error, RecoveryError::Busy), "{error}");
    drop(held);
    contender
        .save(state("shared", "after release"))
        .expect("the lock is released with its guard");
}

#[test]
fn the_lock_file_is_not_treated_as_a_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    store.save(state("chat-1", "kept")).unwrap();
    let report = store.latest().unwrap();
    assert_eq!(report.newest.unwrap().draft, "kept");
    assert!(report.unreadable.is_empty());
    assert!(dir.path().join(".lock").exists());
}

#[test]
fn snapshot_names_may_use_the_owners_own_language() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    let point = store.save(state("chat-1", "kept")).unwrap();
    for name in ["Předávání – 2026", "poznámky ze schůzky", "v1.2", "before"] {
        store.save_named(name, point.clone()).unwrap();
        let restored = store
            .load_named("chat-1", name)
            .unwrap()
            .unwrap_or_else(|| panic!("{name} is readable"));
        assert_eq!(restored.draft, "kept");
    }
}

#[test]
fn every_conversations_named_snapshots_are_listed_and_unreadable_ones_are_named() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    let first = store.save(state("chat-1", "first")).unwrap();
    store.save_named("Alpha", first.clone()).unwrap();
    let second = store.save(state("chat-2", "second")).unwrap();
    store.save_named("Beta", second).unwrap();
    fs::write(dir.path().join("chat-1/snapshots/bad.json"), b"{}").unwrap();

    let list = store.list_all_named().unwrap();
    assert_eq!(list.snapshots.len(), 2);
    let alpha = list
        .snapshots
        .iter()
        .find(|snapshot| snapshot.name == "Alpha")
        .expect("Alpha is listed");
    assert_eq!(alpha.conversation, "chat-1");
    assert_eq!(alpha.lines, 2);
    assert!(
        list.snapshots
            .iter()
            .any(|snapshot| snapshot.name == "Beta"),
        "Beta is listed: {:?}",
        list.snapshots
    );
    assert_eq!(list.unreadable, ["chat-1/bad"]);
}

#[test]
fn requested_settings_and_binding_survive_a_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    let mut state = state("chat-1", "draft");
    state.settings = RecoveredSettings {
        working_context: Some(32_768),
        max_generated: Some(4_096),
        answer_reserve: Some(512),
        reasoning: Some("effort:extended".into()),
    };
    state.binding = Some(RecoveredBinding {
        connection: Some("local".into()),
        provider: "ollama".into(),
        model: "qwen:8b".into(),
        endpoint: "http://127.0.0.1:11434".into(),
        local: true,
    });
    store.save(state.clone()).unwrap();
    let loaded = store.load("chat-1").unwrap().expect("a record");
    assert_eq!(loaded.settings, state.settings);
    assert_eq!(loaded.binding, state.binding);
}

#[test]
fn a_tool_intent_round_trips_without_arguments_or_results() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    let mut state = state("chat-1", "draft");
    state.tool = Some(RecoveredToolIntent {
        label: "server/create_project_text_file".into(),
        state: "requested".into(),
    });
    store.save(state.clone()).unwrap();
    let loaded = store.load("chat-1").unwrap().expect("a record");
    assert_eq!(loaded.tool, state.tool);
}

#[test]
fn a_workspace_reference_round_trips_without_contents() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChatRecoveryStore::new(dir.path());
    let mut state = state("chat-1", "draft");
    state.workspace = Some(RecoveredWorkspace {
        label: "Report".into(),
        revision: "abc123".into(),
        file_count: 2,
        files: vec![RecoveredAttachment {
            relative: "nested/report.txt".into(),
            bytes: 12,
            fingerprint: "sha256:deadbeef".into(),
        }],
    });
    store.save(state.clone()).unwrap();
    let loaded = store.load("chat-1").unwrap().expect("a record");
    assert_eq!(loaded.workspace, state.workspace);
}
