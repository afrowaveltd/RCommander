//! Acceptance tests for the verified work checkpoint.
//!
//! These are real repositories in temporary directories: `rc_git` builds them, the
//! checkpoint records them, and the recovery step is executed rather than assumed.

use super::*;

/// A repository with one commit on `main`.
fn repository() -> (tempfile::TempDir, rc_git::GitRepo) {
    let dir = tempfile::tempdir().unwrap();
    let repo = rc_git::GitRepo::init(dir.path(), "main").expect("a new repository");
    std::fs::write(dir.path().join("a.txt"), b"one").unwrap();
    repo.stage_all().unwrap();
    repo.commit_staged("first", Some(("Test", "test@example.invalid")))
        .unwrap();
    (dir, repo)
}

#[test]
fn a_checkpoint_records_the_branch_and_head_and_reads_back() {
    let (dir, repo) = repository();
    let store = tempfile::tempdir().unwrap();
    let checkpoint = record(dir.path(), store.path(), "switch branch", 1_700_000_000).unwrap();
    assert_eq!(checkpoint.branch.as_deref(), Some("main"));
    assert_eq!(checkpoint.head, repo.head_id());
    assert_eq!(checkpoint.reason, "switch branch");
    assert_eq!(checkpoint.version, 1);

    let read_back = read(&checkpoint.path).unwrap();
    assert_eq!(read_back.branch, checkpoint.branch);
    assert_eq!(read_back.head, checkpoint.head);
    assert_eq!(read_back.repository, checkpoint.repository);
    assert!(checkpoint.recovery_hint().starts_with("git checkout main"));
}

#[test]
fn dirty_state_is_counted_without_changing_the_repository() {
    let (dir, repo) = repository();
    let store = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"changed").unwrap();
    std::fs::write(dir.path().join("new.txt"), b"new").unwrap();
    let before = repo.status().unwrap();
    let checkpoint = record(dir.path(), store.path(), "merge", 1).unwrap();
    assert!(checkpoint.dirty_entries >= 1, "{checkpoint:?}");
    // Recording a checkpoint must not stage, stash or discard anything.
    let after = repo.status().unwrap();
    assert_eq!(before.modified_count(), after.modified_count());
    assert_eq!(before.staged_count(), after.staged_count());
    assert!(dir.path().join("new.txt").exists());
}

#[test]
fn recovery_from_a_recorded_checkpoint_actually_restores_the_branch() {
    let (dir, repo) = repository();
    let store = tempfile::tempdir().unwrap();
    let checkpoint = record(dir.path(), store.path(), "switch branch", 2).unwrap();
    // `create_branch` also switches to it, which is the destructive step here.
    repo.create_branch("work").unwrap();
    assert_eq!(repo.head_branch().as_deref(), Some("work"));

    // The documented recovery step, executed: go back to the recorded branch.
    let recorded = read(&checkpoint.path).unwrap();
    repo.checkout_branch(recorded.branch.as_deref().unwrap(), true)
        .unwrap();
    assert_eq!(repo.head_branch().as_deref(), Some("main"));
    assert_eq!(repo.head_id(), recorded.head);
}

#[test]
fn an_unwritable_checkpoint_directory_is_a_failure_not_a_warning() {
    let (dir, _repo) = repository();
    let store = tempfile::tempdir().unwrap();
    // A file where the directory should be: the record cannot be written.
    let blocked = store.path().join("blocked");
    std::fs::write(&blocked, b"not a directory").unwrap();
    let error = record(dir.path(), &blocked, "switch branch", 3).unwrap_err();
    assert!(error.to_string().contains("checkpoint"), "{error}");
}

#[test]
fn a_truncated_record_is_refused_instead_of_half_trusted() {
    let (dir, _repo) = repository();
    let store = tempfile::tempdir().unwrap();
    let checkpoint = record(dir.path(), store.path(), "switch branch", 4).unwrap();
    std::fs::write(&checkpoint.path, b"{\"version\":1").unwrap();
    let error = read(&checkpoint.path).unwrap_err();
    assert!(error.to_string().contains("cannot decode"), "{error}");
}

#[test]
fn a_directory_that_is_not_a_repository_is_refused() {
    let plain = tempfile::tempdir().unwrap();
    let store = tempfile::tempdir().unwrap();
    let error = record(plain.path(), store.path(), "switch branch", 5).unwrap_err();
    assert!(!error.to_string().is_empty());
}

#[test]
fn a_branch_switch_records_a_checkpoint_the_owner_can_return_to() {
    // The application's own command, not the helper: the guard must be in the path
    // a person or an agent actually invokes.
    let dir = tempfile::tempdir().unwrap();
    let repo = rc_git::GitRepo::init(dir.path().join("repo"), "main").unwrap();
    std::fs::write(dir.path().join("repo/a.txt"), b"one").unwrap();
    repo.stage_all().unwrap();
    repo.commit_staged("first", Some(("Test", "test@example.invalid")))
        .unwrap();
    repo.create_branch("dev").unwrap();
    repo.checkout_branch("main", true).unwrap();

    let root = dir.path().join("repo");
    let mut model = crate::model::Model::for_test(
        rc_core::config::Settings::default(),
        rc_core::location::Location::git(&root, "", ""),
        rc_core::location::Location::local(dir.path()),
    );
    model.config_dir_override = Some(dir.path().to_path_buf());
    model
        .open_in(
            crate::Side::Left,
            rc_core::location::Location::git(&root, "", ""),
        )
        .unwrap();
    let before = repo.head_id();
    assert!(matches!(
        model.git_checkout("dev", false),
        crate::model::CommandOutcome::Ok
    ));
    let checkpoints: Vec<_> = std::fs::read_dir(dir.path().join("checkpoints"))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .collect();
    assert_eq!(checkpoints.len(), 1, "{checkpoints:?}");
    let recorded = read(&checkpoints[0]).unwrap();
    assert_eq!(recorded.branch.as_deref(), Some("main"));
    assert_eq!(recorded.head, before);
    assert_eq!(recorded.reason, "switch branch");
}
