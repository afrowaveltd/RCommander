//! One ordinary task, end to end, with no AI at all (Phase 42.3a).
//!
//! The individual capabilities each have their own fixtures. What none of them proves is that a person can
//! get from "I want to find that file" to "the copy is verified" without falling out of the workflow
//! somewhere in the middle: search returns a result, accepting it moves a panel, the viewer and the editor
//! take the file, the copy asks before it writes, and the checksum proves what arrived.
//!
//! So this is one narrative over **one file**, and every step consumes what the previous one produced: the
//! target is taken from the search's own hits, acceptance goes through the same seam the dialog uses, and the
//! file that is previewed, edited, copied and verified is the same file throughout. That is deliberate — the
//! failure worth catching is a workflow that copies something other than what the person believes is
//! selected, and a fixture that reconstructs paths independently could not catch it.
//!
//! Nothing here configures a provider. The desktop itself is out of scope: no headless fixture can stand in
//! for a window manager, and the boundary is stated where it matters.

use rc_core::config::Settings;
use rc_core::location::Location;
use rcommander::model::dialogs::{SearchMode, SearchState};
use rcommander::model::{CommandOutcome, Dialog, Model, Side};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The temporary tree, kept alive by the fixture rather than leaked.
struct Fixture {
    left: tempfile::TempDir,
    right: tempfile::TempDir,
    model: Model,
    /// Kept only so the profile outlives the model; the model holds the path, not the directory.
    _profile: tempfile::TempDir,
}

impl Fixture {
    fn left(&self) -> &Path {
        self.left.path()
    }

    fn right(&self) -> &Path {
        self.right.path()
    }
}

/// A tree with the awkward parts: nested directories, similar names, a Unicode name, and an occupied
/// destination.
fn fixture() -> Fixture {
    let left = tempfile::tempdir().unwrap();
    let right = tempfile::tempdir().unwrap();
    let profile = tempfile::tempdir().unwrap();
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
    // A destination file with a name of its own, so the comparison has something real to report.
    std::fs::write(right.path().join("kept.txt"), "already here\n").unwrap();
    let mut model = Model::for_test(
        Settings::default(),
        Location::local(left.path()),
        Location::local(right.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    model.focus = Side::Left;
    Fixture {
        left,
        right,
        model,
        _profile: profile,
    }
}

/// Run a search to completion and return the hits the search itself produced.
///
/// The path the workflow uses is taken from here and nowhere else: a search engine that returned nothing, or
/// the wrong file, fails at the next step instead of being papered over by a reconstructed path.
fn search_hits(model: &mut Model, mask: &str) -> Vec<String> {
    let root = model.panel(Side::Left).location().display();
    let mut state = SearchState::new(root);
    state.name_mask = mask.to_string();
    state.mode = SearchMode::Intelligent;
    // The dialog is opened first, exactly as the window does it: that is where the engine's results are
    // published, and reading them from there is what proves the hits a person would click.
    model.open_dialog(Dialog::Search(state.clone()));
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
    match model.dialogs.last().cloned() {
        Some(Dialog::Search(dialog)) => dialog.results.into_iter().map(|hit| hit.path).collect(),
        other => panic!("the search dialog holds the results, got {other:?}"),
    }
}

/// The path of the row under the cursor in one panel.
fn cursor_path(model: &Model, side: Side) -> Option<PathBuf> {
    model
        .panel(side)
        .cursor_entry()
        .map(|entry| entry.path.clone())
}

/// Wait for the background transfers the model schedules, exactly as the window does.
fn settle_transfers(model: &mut Model) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while model.has_active_transfers() {
        assert!(Instant::now() < deadline, "the transfer finished");
        model.poll_transfers();
        std::thread::sleep(Duration::from_millis(2));
    }
    model.poll_transfers();
}

#[test]
fn a_person_finds_previews_edits_copies_and_verifies_one_file_without_ai() {
    let mut fixture = fixture();
    assert!(
        fixture
            .model
            .settings
            .agent
            .model_catalog
            .connections
            .is_empty(),
        "this workflow needs no provider at all"
    );

    // 1-2. Find the file. The mask names it, and the hits are the search's own answer.
    let hits = search_hits(&mut fixture.model, "report-2025.md");
    let expected = fixture.left().join("archive").join("report-2025.md");
    assert_eq!(
        hits.len(),
        1,
        "the search returns the one file the mask names: {hits:?}"
    );
    assert_eq!(
        std::path::Path::new(&hits[0]),
        expected.as_path(),
        "the search returns the one file the mask names"
    );
    let target = PathBuf::from(&hits[0]);
    assert!(target.exists());

    // 3-4. Accept the result through the seam the dialog uses. The panel that moves is the one the owner is
    // not working in, because neither panel is in `archive` yet.
    let before_focus = fixture.model.focus;
    assert_eq!(
        fixture
            .model
            .accept_search_result(SearchMode::Intelligent, &target),
        CommandOutcome::Ok
    );
    let revealed = fixture.model.focus;
    assert_ne!(
        revealed, before_focus,
        "intelligent reveal keeps the owner's place"
    );
    assert_eq!(
        cursor_path(&fixture.model, revealed).as_deref(),
        Some(target.as_path()),
        "the revealed row is the file the search returned, by path"
    );

    // 5-6. F3 hands exactly that path to the view layer, and closing it changes neither the panel nor the row.
    // This is the boundary of what a headless fixture proves: the model's half of F3, and the state the window
    // must preserve. Opening a window and restoring desktop focus is native acceptance.
    assert_eq!(
        fixture.model.execute("cm_list"),
        CommandOutcome::OpenFile(target.clone())
    );
    assert_eq!(
        fixture.model.focus, revealed,
        "the preview did not steal focus"
    );
    assert_eq!(
        cursor_path(&fixture.model, revealed).as_deref(),
        Some(target.as_path())
    );

    // 7-8. F4 opens the same file, and a controlled edit is saved through the editor's own path.
    assert_eq!(
        fixture.model.execute("cm_edit"),
        CommandOutcome::OpenFile(target.clone())
    );
    fixture.model.open_editor_for(&target).unwrap();
    let written = "# Report 2025\n\nEdited while testing.\n";
    fixture
        .model
        .editor
        .as_mut()
        .expect("the editor is open on the file")
        .text = written.to_string();
    assert_eq!(fixture.model.editor_save(), CommandOutcome::Ok);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), written);

    // 9. The preview now carries the edit, because the viewer reads the file when it opens.
    let loaded = rc_viewer::load(&target, &rc_viewer::ViewerOptions::default())
        .expect("the edited file previews");
    let painted = match &loaded.content {
        rc_viewer::ViewerContent::Text(text) => text.text.clone(),
        other => panic!("a Markdown file previews as text: {other:?}"),
    };
    assert!(painted.contains("Edited while testing."), "{painted}");

    // 10-11. Copy *that same file* to the other panel through the reviewed transfer. The application decides
    // where it goes (the other panel's folder); the fixture reads that from the review rather than assuming it,
    // then puts a file of the same name there so the copy meets a collision.
    let source_body = std::fs::read_to_string(&target).unwrap();
    fixture.model.focus = revealed;
    fixture
        .model
        .panel_mut(revealed)
        .selection
        .set(["report-2025.md"]);
    assert_eq!(fixture.model.execute("cm_copy"), CommandOutcome::Ok);
    let Some(Dialog::Transfer(state)) = fixture.model.dialogs.last().cloned() else {
        panic!(
            "the copy asks before it writes: {:?}",
            fixture.model.dialogs.last()
        );
    };
    let destination = PathBuf::from(&state.destination);
    assert!(destination.is_dir(), "the copy has a destination folder");
    // The destination is the *other* panel's folder, and specifically not the folder the file came from.
    let other = revealed.other();
    assert_eq!(
        destination,
        fixture
            .model
            .panel(other)
            .location()
            .as_path()
            .map(Path::to_path_buf)
            .unwrap_or_default(),
        "the copy goes to the other panel"
    );
    assert_ne!(
        destination,
        target.parent().unwrap().to_path_buf(),
        "the copy does not land beside the file it copies"
    );
    std::fs::write(destination.join("report-2025.md"), "already here\n").unwrap();
    fixture.model.dialogs.pop();
    let mut state = state;
    state.overwrite = rc_core::ops::OverwriteMode::Rename;
    state.ask_overwrite = false;
    fixture.model.start_transfer(&state);
    settle_transfers(&mut fixture.model);
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        source_body,
        "a copy leaves the original exactly as it was"
    );
    assert_eq!(
        std::fs::read_to_string(destination.join("report-2025.md")).unwrap(),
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
                .is_some_and(|name| name.starts_with("report-2025") && name != "report-2025.md")
        })
        .expect("the copy arrived beside the existing file");
    assert_eq!(
        std::fs::read_to_string(&copied).unwrap(),
        source_body,
        "the arrived file carries the bytes of the file that was searched for, previewed and edited"
    );

    // 12. Verify what arrived with the application's checksum machinery, not by comparing strings.
    let cancel = rc_core::ops::CancelToken::new();
    let algorithm = rc_core::checksum::Algorithm::Sha256;
    let source_digest = rc_core::checksum::hash_file(&target, algorithm, &cancel).unwrap();
    let copied_digest = rc_core::checksum::hash_file(&copied, algorithm, &cancel).unwrap();
    assert_eq!(
        source_digest, copied_digest,
        "the copy is byte-identical to the file it was made from"
    );

    // 13. Compare the two directories and check the *result*, not merely that the command ran. The copy's name
    // exists on one side only, which is the difference a person is looking for.
    fixture.model.focus = Side::Left;
    // One file that really is identical in both folders, so the comparison has both a difference and a match
    // to report. The panels are refreshed through the same call a navigation makes.
    let shared = "identical in both places\n";
    // Written into the two folders the panels are *actually* showing — after a reveal that is not
    // necessarily where the process started, and the fixture reads it rather than assuming it.
    for side in [Side::Left, Side::Right] {
        let shown = fixture
            .model
            .panel(side)
            .location()
            .as_path()
            .expect("a local panel folder")
            .to_path_buf();
        std::fs::write(shown.join("shared.txt"), shared).unwrap();
    }
    for side in [Side::Left, Side::Right] {
        fixture.model.focus = side;
        fixture.model.refresh_active();
    }
    fixture.model.focus = Side::Left;
    assert_eq!(fixture.model.compare_directories(), CommandOutcome::Ok);
    let Some(Dialog::Compare(compare)) = fixture.model.dialogs.last().cloned() else {
        panic!(
            "the comparison shows its rows: {:?}",
            fixture.model.dialogs.last()
        );
    };
    let status_of = |name: &str| {
        compare
            .rows
            .iter()
            .find(|row| row.name == name)
            .map(|row| row.status.clone())
    };
    let copied_name = copied
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the copy has a name")
        .to_string();
    let side = status_of(&copied_name).unwrap_or_else(|| {
        panic!(
            "the comparison lists the copied name: {:?}",
            compare.rows.iter().map(|row| &row.name).collect::<Vec<_>>()
        )
    });
    assert_ne!(side, "=", "a name on one side is a difference, not a match");
    assert_eq!(
        status_of("shared.txt").as_deref(),
        Some("="),
        "a name on both sides with the same content compares equal: {:?}",
        compare
            .rows
            .iter()
            .map(|row| (&row.name, &row.status))
            .collect::<Vec<_>>()
    );
}

#[test]
fn the_same_workflow_holds_for_a_unicode_name() {
    let mut fixture = fixture();
    let hits = search_hits(&mut fixture.model, "žluťoučký-kůň.md");
    assert_eq!(hits.len(), 1, "the unicode name is found: {hits:?}");
    let target = PathBuf::from(&hits[0]);
    assert_eq!(
        target.file_name().and_then(|name| name.to_str()),
        Some("žluťoučký-kůň.md")
    );

    assert_eq!(
        fixture
            .model
            .accept_search_result(SearchMode::Intelligent, &target),
        CommandOutcome::Ok
    );
    let side = fixture.model.focus;
    assert_eq!(
        cursor_path(&fixture.model, side).as_deref(),
        Some(target.as_path())
    );

    fixture.model.open_editor_for(&target).unwrap();
    fixture
        .model
        .editor
        .as_mut()
        .expect("the editor is open on the file")
        .text = "# Unicode filename\n\nSaved.\n".to_string();
    assert_eq!(fixture.model.editor_save(), CommandOutcome::Ok);
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "# Unicode filename\n\nSaved.\n"
    );
}

#[test]
fn a_copy_whose_source_disappears_reports_itself_and_changes_nothing() {
    let mut fixture = fixture();
    let source = fixture.left().join("report.md");
    let destination = fixture.right().to_path_buf();

    fixture
        .model
        .panel_mut(Side::Left)
        .selection
        .set(["report.md"]);
    assert_eq!(fixture.model.execute("cm_copy"), CommandOutcome::Ok);
    let Some(Dialog::Transfer(state)) = fixture.model.dialogs.last().cloned() else {
        panic!("the copy asks first");
    };
    fixture.model.dialogs.pop();
    // The source goes between the question and the answer.
    std::fs::remove_file(&source).unwrap();
    fixture.model.start_transfer(&state);
    settle_transfers(&mut fixture.model);

    assert!(
        fixture.model.last_error.is_some(),
        "the missing source is reported rather than silently skipped"
    );
    // Nothing was invented, and the file that was already there is byte-for-byte what it was.
    assert_eq!(
        std::fs::read_to_string(destination.join("kept.txt")).unwrap(),
        "already here\n",
        "an interrupted copy does not touch the destination"
    );
    assert!(
        !destination.join("report.md").exists(),
        "the copy did not appear despite its source being gone"
    );
}

#[test]
fn cancelling_a_copy_leaves_the_destination_untouched() {
    let mut fixture = fixture();
    fixture.model.focus = Side::Left;
    fixture
        .model
        .panel_mut(Side::Left)
        .selection
        .set(["archive"]);
    assert_eq!(fixture.model.execute("cm_copy"), CommandOutcome::Ok);
    let Some(Dialog::Transfer(state)) = fixture.model.dialogs.last().cloned() else {
        panic!("the copy asks first");
    };
    fixture.model.dialogs.pop();
    fixture.model.start_transfer(&state);
    // Stop is the same control the window offers while a transfer runs.
    fixture.model.cancel_transfers();
    settle_transfers(&mut fixture.model);

    // The source tree is intact, and the destination holds nothing but the file that was already there.
    assert!(
        fixture
            .left()
            .join("archive")
            .join("report-2025.md")
            .exists(),
        "cancelling a copy does not remove the source"
    );
    let mut arrivals: Vec<String> = std::fs::read_dir(fixture.right())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    arrivals.sort();
    assert_eq!(
        arrivals,
        vec!["kept.txt".to_string()],
        "a cancelled copy does not leave a partial tree behind"
    );
}
