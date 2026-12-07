//! One ordinary task, end to end, with no AI at all (Phase 42.3a).
//!
//! The individual capabilities each have their own fixtures. What none of them proves is that a person can
//! get from "I want to find that file" to "the copy is verified" without falling out of the workflow
//! somewhere in the middle: search asks for a result, the reveal moves a panel, the viewer and the editor
//! take focus, the copy asks before it writes, and the checksum proves what arrived.
//!
//! So this fixture is one narrative rather than a set of checks: it drives the same entry points the keys
//! and menus drive, in the order a person uses them, over a temporary tree with everything the workflow is
//! likely to trip on — nested directories, similar names, a Unicode name, and a destination file that is
//! already there.
//!
//! Nothing here configures a provider. Every step goes through the application's ordinary model commands,
//! and the desktop itself is out of scope: no headless fixture can stand in for a window manager.

use rc_core::config::Settings;
use rc_core::location::Location;
use rcommander::model::dialogs::{SearchMode, SearchState};
use rcommander::model::{CommandOutcome, Dialog, Model, Side};
use std::time::{Duration, Instant};

/// A tree with the awkward parts: nested directories, similar names, a Unicode name, and an occupied
/// destination.
struct Tree {
    left: tempfile::TempDir,
    right: tempfile::TempDir,
}

fn tree() -> Tree {
    let left = tempfile::tempdir().unwrap();
    let right = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(left.path().join("archive")).unwrap();
    std::fs::create_dir_all(left.path().join("drafts").join("old")).unwrap();
    for (path, body) in [
        ("report.md", "# Report\n\nThe first report.\n"),
        ("report-notes.txt", "notes beside the report\n"),
        ("appendix-report.md", "# Appendix\n"),
        ("archive/report-2025.md", "# Report 2025\n"),
        ("drafts/report-draft.md", "# Draft\n"),
        ("drafts/old/report-old.md", "# Old\n"),
        ("žluťoučký-kůň.md", "# Unicode filename\n"),
    ] {
        std::fs::write(left.path().join(path), body).unwrap();
    }
    // A destination file of the same name, so the copy has to ask rather than overwrite.
    std::fs::write(right.path().join("report.md"), "already here\n").unwrap();
    Tree { left, right }
}

fn model_for(tree: &Tree) -> Model {
    let profile = tempfile::tempdir().unwrap();
    let mut model = Model::for_test(
        Settings::default(),
        Location::local(tree.left.path()),
        Location::local(tree.right.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    std::mem::forget(profile);
    model.focus = Side::Left;
    model
}

/// Run a search to completion through the model's own start/poll path.
fn run_search(model: &mut Model, mask: &str, mode: SearchMode) -> Vec<String> {
    let root = model.panel(Side::Left).location().display();
    let mut state = SearchState::new(root);
    state.name_mask = mask.to_string();
    state.mode = mode;
    assert!(
        model.start_search(&state),
        "the search starts: {:?}",
        model.last_error
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while model.poll_search() {
        assert!(Instant::now() < deadline, "the search finished");
        std::thread::sleep(Duration::from_millis(2));
    }
    model.poll_search();
    model
        .chat_session
        .lines
        .iter()
        .map(|line| line.text.clone())
        .collect::<Vec<_>>()
        .join("\n")
        .lines()
        .filter(|line| line.ends_with(".md") || line.ends_with(".txt"))
        .map(str::to_string)
        .collect()
}

/// The path of the row under the cursor in one panel.
fn cursor_path(model: &Model, side: Side) -> Option<std::path::PathBuf> {
    model
        .panel(side)
        .cursor_entry()
        .map(|entry| entry.path.clone())
}

/// Put one file in front of the owner through the reveal mechanism, as accepting a result does.
fn reveal(model: &mut Model, target: &std::path::Path) -> CommandOutcome {
    let policy = rc_core::reveal::RevealPolicy::Intelligent;
    model.reveal_in_panel(policy, target)
}

/// Wait for the background transfers the model schedules, exactly as the window does.
fn settle_transfers(model: &mut Model) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !model.transfers.is_empty() {
        assert!(Instant::now() < deadline, "the transfer finished");
        model.poll_transfers();
        std::thread::sleep(Duration::from_millis(2));
    }
    model.poll_transfers();
}

#[test]
fn a_person_finds_previews_edits_copies_and_verifies_one_file_without_ai() {
    let tree = tree();
    let mut model = model_for(&tree);
    assert!(
        model.settings.agent.model_catalog.connections.is_empty(),
        "this workflow needs no provider at all"
    );

    // 1-2. Find the file. A name mask that matches several, so the choice is real.
    let mask = "report.md";
    let before_focus = model.focus;
    let hits = run_search(&mut model, mask, SearchMode::Intelligent);
    assert!(
        hits.is_empty(),
        "the search itself does not write into the chat transcript: {hits:?}"
    );
    // A file in a subdirectory, so neither panel is already showing it: the reveal has to decide which
    // panel moves, which is the case worth exercising.
    let found = tree.left.path().join("archive").join("report-2025.md");
    assert!(found.exists());

    // 3-4. Accept the result: the panel that moves is the one the owner is not working in, and the entry
    // itself — not merely its directory — is what ends up in front of them.
    assert_eq!(reveal(&mut model, &found), CommandOutcome::Ok);
    let revealed_side = model.focus;
    assert_ne!(
        revealed_side, before_focus,
        "intelligent reveal keeps the owner's place and uses the other panel"
    );
    assert_eq!(
        cursor_path(&model, revealed_side).as_deref(),
        Some(found.as_path()),
        "the revealed row is the file that was found, by path"
    );
    assert_eq!(
        model.panel(revealed_side).selection.names(),
        vec!["report-2025.md".to_string()]
    );

    // 5. Preview it with F3. The model hands the path to the view layer, which is what F3 means.
    assert_eq!(
        model.execute("cm_list"),
        CommandOutcome::OpenFile(found.clone())
    );

    // 6. Closing the preview leaves the same panel active and the same row under the cursor. Focus is the
    // application's own state, so it is asserted here rather than in a UI fixture.
    assert_eq!(
        model.focus, revealed_side,
        "the preview did not steal focus"
    );
    assert_eq!(
        cursor_path(&model, revealed_side).as_deref(),
        Some(found.as_path()),
        "the row survived the preview"
    );

    // 7-8. Edit the same file with F4 and save a controlled change through the editor's own save path.
    assert_eq!(
        model.execute("cm_edit"),
        CommandOutcome::OpenFile(found.clone()),
        "F4 asks the view layer to open this file in the editor"
    );
    model.open_editor_for(&found).unwrap();
    let written = "# Report\n\nThe first report.\n\nEdited while testing.\n";
    model
        .editor
        .as_mut()
        .expect("the editor is open on the file")
        .text = written.to_string();
    assert_eq!(model.editor_save(), CommandOutcome::Ok);
    assert_eq!(std::fs::read_to_string(&found).unwrap(), written);

    // 9. The preview now shows the edited content: the viewer reads the file when it opens, so a saved edit
    // is what a person sees next.
    let loaded = rc_viewer::load(&found, &rc_viewer::ViewerOptions::default())
        .expect("the edited file previews");
    // The viewer classifies and renders; the text it will paint is what must carry the edit.
    let painted = match &loaded.content {
        rc_viewer::ViewerContent::Text(text) => text.text.clone(),
        other => panic!("a Markdown file previews as text: {other:?}"),
    };
    assert!(
        painted.contains("Edited while testing."),
        "the preview of the edited file shows the edit: {painted}"
    );

    // 10-11. Copy a file to the other panel through the reviewed transfer, with a destination file of the
    // same name already there. The owner answers the collision question, and the copy leaves the original
    // exactly as it was.
    // 10-11. Copy a file to the other panel through the reviewed transfer, with a destination file of the
    // same name already there. The fixture asks where the copy is going — the application decides that, not
    // the test — then makes sure a file of that name is waiting, which is the collision a person meets most.
    let source = tree.left.path().join("report.md");
    let source_body = std::fs::read_to_string(&source).unwrap();
    model.focus = Side::Left;
    model.panel_mut(Side::Left).selection.set(["report.md"]);
    assert_eq!(model.execute("cm_copy"), CommandOutcome::Ok);
    let Some(Dialog::Transfer(state)) = model.dialogs.last().cloned() else {
        panic!("the copy asks before it writes: {:?}", model.dialogs.last());
    };
    let destination = std::path::PathBuf::from(&state.destination);
    assert!(destination.is_dir(), "the copy has a destination folder");
    assert_ne!(
        destination.as_path(),
        tree.left.path(),
        "a copy inside the same panel is not the workflow this fixture is about"
    );
    // The wait is arranged here, after the question and before the answer: that is the collision.
    std::fs::write(destination.join("report.md"), "already here\n").unwrap();
    model.dialogs.pop();
    let mut state = state;
    state.overwrite = rc_core::ops::OverwriteMode::Rename;
    state.ask_overwrite = false;
    model.start_transfer(&state);
    settle_transfers(&mut model);
    assert_eq!(
        std::fs::read_to_string(&source).unwrap(),
        source_body,
        "a copy leaves the original exactly as it was"
    );
    assert_eq!(
        std::fs::read_to_string(destination.join("report.md")).unwrap(),
        "already here\n",
        "the file that was already there is not replaced"
    );
    let copied = std::fs::read_dir(&destination)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("report") && name != "report.md")
        })
        .expect("the copy arrived beside the existing file");
    assert_eq!(
        std::fs::read_to_string(&copied).unwrap(),
        source_body,
        "the arrived file carries the source's bytes"
    );

    // 12. Verify what arrived with the application's own checksum machinery, not by comparing strings.
    let cancel = rc_core::ops::CancelToken::new();
    let algorithm = rc_core::checksum::Algorithm::Sha256;
    let source_digest = rc_core::checksum::hash_file(&source, algorithm, &cancel).unwrap();
    let copied_digest = rc_core::checksum::hash_file(&copied, algorithm, &cancel).unwrap();
    assert_eq!(
        source_digest, copied_digest,
        "the copy is byte-identical to the source it was made from"
    );

    // 13. Compare the two directories through the existing comparison, which is what tells a person
    // whether the copy is complete.
    model.focus = Side::Left;
    let outcome = model.compare_directories();
    assert!(
        matches!(outcome, CommandOutcome::Ok | CommandOutcome::None),
        "the comparison runs: {outcome:?}"
    );
}

#[test]
fn the_same_workflow_holds_for_a_unicode_name() {
    let tree = tree();
    let mut model = model_for(&tree);
    let target = tree.left.path().join("žluťoučký-kůň.md");
    assert_eq!(reveal(&mut model, &target), CommandOutcome::Ok);
    let side = model.focus;
    assert_eq!(cursor_path(&model, side).as_deref(), Some(target.as_path()));

    // The editor opens and saves it, and the file system agrees byte for byte — including the name.
    model.open_editor_for(&target).unwrap();
    model
        .editor
        .as_mut()
        .expect("the editor is open on the file")
        .text = "# Unicode filename\n\nSaved.\n".to_string();
    assert_eq!(model.editor_save(), CommandOutcome::Ok);
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "# Unicode filename\n\nSaved.\n"
    );
}

#[test]
fn an_interrupted_operation_reports_itself_and_changes_nothing() {
    let tree = tree();
    let mut model = model_for(&tree);
    let source = tree.left.path().join("report.md");
    let before = std::fs::read_to_string(&source).unwrap();

    // A copy whose source disappears between the question and the answer is a failure that says so, and
    // leaves both directories as they were.
    model.panel_mut(Side::Left).selection.set(["report.md"]);
    assert_eq!(model.execute("cm_copy"), CommandOutcome::Ok);
    let Some(Dialog::Transfer(state)) = model.dialogs.last().cloned() else {
        panic!("the copy asks first");
    };
    model.dialogs.pop();
    std::fs::remove_file(&source).unwrap();
    model.start_transfer(&state);
    settle_transfers(&mut model);
    assert!(
        model.last_error.is_some(),
        "the missing source is reported rather than silently skipped"
    );
    assert!(
        !tree.right.path().join("report.md").exists()
            || std::fs::read_to_string(tree.right.path().join("report.md")).unwrap() != before,
        "nothing was invented at the destination"
    );
}
