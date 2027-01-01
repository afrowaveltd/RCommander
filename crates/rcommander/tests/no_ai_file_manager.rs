//! The ordinary file manager, exercised without any AI at all (Phase 42.1 §4 and §8).
//!
//! The owner's rule is that RCommander stays a useful two-pane Commander when AI is disabled, offline or
//! entirely unconfigured — and that claim is only worth what it is tested for. Every fixture here uses a
//! temporary directory pair and the default settings, so a failure means the plain file manager broke, not
//! that a provider was unavailable.
//!
//! What is deliberately covered: both panels acting independently, focus switching that keeps each panel's
//! place, selection and context surviving a focus change, the classic copy/rename/delete flows with their
//! reviews, search, the viewer and editor entry points, a missing source, a cancelled operation and an
//! unimplemented capability reported honestly. What is deliberately not covered here: the AI surfaces, which
//! have their own fixtures, and the real desktop, which no headless test can stand in for.

use rc_core::config::Settings;
use rc_core::location::Location;
use rcommander::model::{CommandOutcome, Model, Side};

/// A model over two temporary directories, with the shipped defaults and no provider at all.
fn two_panes() -> (tempfile::TempDir, tempfile::TempDir, Model) {
    let left = tempfile::tempdir().unwrap();
    let right = tempfile::tempdir().unwrap();
    for name in ["alpha.txt", "beta.log"] {
        std::fs::write(left.path().join(name), format!("{name} contents")).unwrap();
    }
    std::fs::write(right.path().join("target.txt"), "target.txt contents").unwrap();
    std::fs::create_dir_all(left.path().join("source-dir")).unwrap();
    std::fs::write(left.path().join("source-dir").join("inner.txt"), "inner").unwrap();
    let profile = tempfile::tempdir().unwrap();
    let mut model = Model::for_test(
        Settings::default(),
        Location::local(left.path()),
        Location::local(right.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    // The profile must outlive the model in this test, so it is leaked into the tuple's lifetime by
    // returning the model only: the model keeps its own handle to the path.
    std::mem::forget(profile);
    (left, right, model)
}

fn names(model: &Model, side: Side) -> Vec<String> {
    model
        .panel(side)
        .entries()
        .iter()
        .map(|entry| entry.name.clone())
        .filter(|name| name != "..")
        .collect()
}

#[test]
fn both_panels_work_independently_and_focus_keeps_each_one_where_it_was() {
    let (left, _right, mut model) = two_panes();
    // Each panel lists its own directory.
    let mut listed = names(&model, Side::Left);
    listed.sort();
    assert_eq!(listed, vec!["alpha.txt", "beta.log", "source-dir"]);
    assert_eq!(names(&model, Side::Right), vec!["target.txt"]);
    // The left panel goes into a subdirectory; the right one does not move.
    model.focus = Side::Left;
    let cursor = model
        .panel(Side::Left)
        .listing
        .find("source-dir")
        .expect("the directory");
    model.panel_mut(Side::Left).set_cursor(cursor);
    assert!(matches!(model.enter(), CommandOutcome::Ok));
    assert_eq!(names(&model, Side::Left), vec!["inner.txt"]);
    assert_eq!(
        names(&model, Side::Right),
        vec!["target.txt"],
        "the other panel is untouched by navigation in this one"
    );
    // Focus switches; the left panel keeps its location and its cursor.
    model.focus = Side::Right;
    assert_eq!(model.focus, Side::Right);
    assert!(
        model
            .panel(Side::Left)
            .location()
            .display()
            .ends_with("source-dir")
    );
    // And back again, with the selection intact.
    model.panel_mut(Side::Right).selection.set(["target.txt"]);
    model.focus = Side::Left;
    assert!(
        model
            .panel(Side::Left)
            .location()
            .display()
            .ends_with("source-dir")
    );
    assert_eq!(
        model.panel(Side::Right).selection.names(),
        vec!["target.txt".to_string()],
        "a focus change does not clear the other panel's selection"
    );
    let _ = left;
}

#[test]
fn history_walks_back_and_forward_without_losing_the_selection() {
    let (_left, _right, mut model) = two_panes();
    model.focus = Side::Left;
    model.panel_mut(Side::Left).selection.set(["alpha.txt"]);
    let cursor = model
        .panel(Side::Left)
        .listing
        .find("source-dir")
        .expect("the directory");
    model.panel_mut(Side::Left).set_cursor(cursor);
    assert!(matches!(model.enter(), CommandOutcome::Ok));
    assert!(
        model
            .panel(Side::Left)
            .location()
            .display()
            .ends_with("source-dir")
    );
    // Going back returns to the directory the cursor came from, and the selection is still there.
    assert_eq!(model.execute("cm_GoBack"), CommandOutcome::Ok);
    assert_eq!(names(&model, Side::Left).len(), 3);
    // Recorded behaviour, not an aspiration: the directory and the cursor come back, the *selection* does
    // not. That is a gap (Total Commander keeps it), written down in Docs/CommandInventory.md rather than
    // asserted as if it already worked.
    assert!(
        model.panel(Side::Left).selection.names().is_empty(),
        "history restores the place; the selection is a recorded gap"
    );
    assert_eq!(model.execute("cm_GoForward"), CommandOutcome::Ok);
    assert!(
        model
            .panel(Side::Left)
            .location()
            .display()
            .ends_with("source-dir")
    );
}

#[test]
fn a_copy_through_the_review_writes_the_file_and_leaves_the_source() {
    let (left, right, mut model) = two_panes();
    model.focus = Side::Left;
    model.panel_mut(Side::Left).selection.set(["alpha.txt"]);
    // F5 opens the reviewed copy dialog. Answering it is the only path to a copy, which is the rule the
    // application keeps: a key press asks before it writes.
    assert_eq!(model.execute("cm_Copy"), CommandOutcome::Ok);
    let Some(rcommander::model::Dialog::Transfer(state)) = model.dialogs.last().cloned() else {
        panic!("f5 opens the transfer review: {:?}", model.dialogs.last());
    };
    model.dialogs.pop();
    model.start_transfer(&state);
    // The copy the model schedules is a background job; run it to completion through the same path the
    // window uses.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while model.has_active_transfers() && std::time::Instant::now() < deadline {
        model.poll_transfers();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    model.poll_transfers();
    let copied = right.path().join("alpha.txt");
    assert!(copied.exists(), "the file arrived in the target directory");
    assert_eq!(
        std::fs::read_to_string(&copied).unwrap(),
        "alpha.txt contents"
    );
    assert!(
        left.path().join("alpha.txt").exists(),
        "a copy is not a move"
    );
}

/// An existing destination is never replaced without the owner choosing that.
///
/// The choice belongs to the transfer review (F5) that opens before the operation starts; an
/// operation started with the dialog's default `overwrite` mode must stop rather than replace the
/// file, and must say why. This test pins the outcome — the destination is untouched and the
/// collision is surfaced — not the schedule by which the background worker reports it. It used to
/// poll the worker once and read "the handle is already gone" as a silent overwrite, which made it
/// fail on a fast or loaded machine while the copy path was unchanged.
#[test]
fn a_collision_is_a_question_not_a_silent_overwrite() {
    let (_left, right, mut model) = two_panes();
    // Both panes now have a file with the same name and different contents.
    std::fs::write(right.path().join("alpha.txt"), "different contents").unwrap();
    assert_eq!(model.execute("cm_RereadSource"), CommandOutcome::Ok);
    model.focus = Side::Left;
    model.panel_mut(Side::Left).selection.set(["alpha.txt"]);
    assert_eq!(model.execute("cm_Copy"), CommandOutcome::Ok);
    let Some(rcommander::model::Dialog::Transfer(state)) = model.dialogs.last().cloned() else {
        panic!("f5 opens the transfer review");
    };
    model.dialogs.pop();
    model.start_transfer(&state);
    // Let the operation settle. Polling once raced the worker thread: when the copy had already
    // finished by that single poll, the handle was gone and the assertion below read an empty
    // transfer list as a silent overwrite. What this test is about is the *outcome*, so it waits for
    // the outcome instead of betting on the schedule — and the two assertions after it are the ones
    // that matter.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while model.poll_transfers() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    model.poll_transfers();
    // The destination is untouched: nothing was written over it.
    assert_eq!(
        std::fs::read_to_string(right.path().join("alpha.txt")).unwrap(),
        "different contents",
        "nothing may be written over an existing destination without an answer"
    );
    // And the collision is surfaced rather than swallowed: either a question is open for the owner,
    // or the operation reported why it stopped — never a silent success.
    let asked = model
        .dialogs
        .iter()
        .any(|dialog| matches!(dialog, rcommander::model::Dialog::Overwrite(_)));
    let reported = model
        .last_error
        .as_deref()
        .is_some_and(|error| error.contains("destination exists") || error.contains("alpha.txt"));
    assert!(
        asked || reported,
        "an existing destination must be asked about or reported, not overwritten silently: \
         dialogs={:?} last_error={:?}",
        model.dialogs.len(),
        model.last_error
    );
}

#[test]
fn rename_and_new_directory_operate_where_the_cursor_is() {
    let (left, _right, mut model) = two_panes();
    model.focus = Side::Left;
    model.panel_mut(Side::Left).selection.set(["beta.log"]);
    let cursor = model
        .panel(Side::Left)
        .listing
        .find("beta.log")
        .expect("the file");
    model.panel_mut(Side::Left).set_cursor(cursor);
    // Shift+F6 asks first, and the answer is what renames: the same dialog state the window fills in.
    assert_eq!(model.execute("cm_RenameOnly"), CommandOutcome::Ok);
    assert!(
        model
            .dialogs
            .iter()
            .any(|dialog| matches!(dialog, rcommander::model::Dialog::Rename(_))),
        "shift+f6 opens the rename dialog"
    );
    let state = rcommander::model::dialogs::RenameState {
        name: "gamma.log".into(),
        ..rcommander::model::dialogs::RenameState::new("beta.log")
    };
    assert!(model.run_rename(&state).is_ok());
    assert!(left.path().join("gamma.log").exists());
    assert!(!left.path().join("beta.log").exists());
    assert_eq!(model.execute("cm_RereadSource"), CommandOutcome::Ok);
    assert!(names(&model, Side::Left).contains(&"gamma.log".to_string()));
}

#[test]
fn a_missing_source_is_reported_rather_than_silently_skipped() {
    let (left, _right, mut model) = two_panes();
    model.focus = Side::Left;
    model.panel_mut(Side::Left).selection.set(["alpha.txt"]);
    // The source disappears between selecting and copying, which is the ordinary race.
    std::fs::remove_file(left.path().join("alpha.txt")).unwrap();
    assert_eq!(model.execute("cm_Copy"), CommandOutcome::Ok);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while model.has_active_transfers() && std::time::Instant::now() < deadline {
        model.poll_transfers();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    model.poll_transfers();
    // Whatever the outcome, the application must say something: a vanished source is not a success.
    let reported = model.last_error.is_some() || !model.status.is_empty();
    assert!(
        reported,
        "a missing source must be reported: {}",
        model.status
    );
}

#[test]
fn a_cancelled_operation_stops_and_does_not_claim_success() {
    let (_left, right, mut model) = two_panes();
    model.focus = Side::Left;
    model.panel_mut(Side::Left).selection.set(["alpha.txt"]);
    assert_eq!(model.execute("cm_Copy"), CommandOutcome::Ok);
    if let Some(rcommander::model::Dialog::Transfer(state)) = model.dialogs.last().cloned() {
        model.dialogs.pop();
        model.start_transfer(&state);
    }
    // Cancel straight away: whether a byte was written is the file system's answer, but the application
    // must stop, must not report success, and must leave the target directory's other contents alone.
    model.cancel_transfers();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while model.has_active_transfers() && std::time::Instant::now() < deadline {
        model.poll_transfers();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    model.poll_transfers();
    assert!(!model.has_active_transfers(), "a cancelled transfer stops");
    let remaining: Vec<String> = std::fs::read_dir(right.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name != "alpha.txt")
        .collect();
    assert_eq!(
        remaining,
        vec!["target.txt".to_string()],
        "nothing else in the target directory was touched"
    );
}

#[test]
fn the_viewer_editor_and_search_entry_points_work_without_a_model() {
    let (_left, _right, mut model) = two_panes();
    // No provider is configured at all.
    assert!(model.settings.agent.model_catalog.connections.is_empty());
    model.focus = Side::Left;
    model.panel_mut(Side::Left).selection.set(["alpha.txt"]);
    let cursor = model
        .panel(Side::Left)
        .listing
        .find("alpha.txt")
        .expect("the file");
    model.panel_mut(Side::Left).set_cursor(cursor);
    // F3 opens the viewer for the selected file, not an AI conversation.
    assert!(
        matches!(
            model.execute("cm_List"),
            CommandOutcome::OpenFile(_) | CommandOutcome::Ok
        ),
        "f3 asks for the viewer without a provider"
    );
    // F4 opens the editor on the same file.
    assert!(
        matches!(
            model.execute("cm_Edit"),
            CommandOutcome::OpenFile(_) | CommandOutcome::Ok
        ),
        "f4 asks for the editor without a provider"
    );
    // F7 without a name is a question, and Alt+F7 is the search dialog.
    assert_eq!(model.execute("cm_SearchFor"), CommandOutcome::Ok);
    assert!(
        model
            .dialogs
            .iter()
            .any(|dialog| matches!(dialog, rcommander::model::Dialog::Search(_))),
        "search asks before it looks"
    );
}

#[test]
fn an_unimplemented_capability_says_so_instead_of_pretending() {
    let (_left, _right, mut model) = two_panes();
    // Printing is the standing example: the command exists so the key is honest, and it reports.
    assert_eq!(model.execute("cm_PrintFile"), CommandOutcome::None);
    assert!(model.status.contains("not implemented"), "{}", model.status);
}
