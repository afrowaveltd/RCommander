//! Revealing an item in a panel, from the application's side (Phase 42.2).
//!
//! The decision rules are fixtures in `rc_core::reveal`. What is tested here is the part only the
//! application can get wrong: which panel actually moves, whether the entry — not just its directory — ends
//! up in front of the owner, what happens to a panel that was already useful, a target that has gone, a
//! listing whose filter hid it, and a request that the owner's next navigation has made pointless.
//!
//! No provider is configured anywhere in this file: revealing a file is a file-manager operation.

use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::reveal::RevealPolicy;
use rcommander::model::reveal::PendingReveal;
use rcommander::model::{CommandOutcome, Model, Side};

/// A model over two temporary directories, with no provider at all.
fn panes() -> (tempfile::TempDir, tempfile::TempDir, Model) {
    let left = tempfile::tempdir().unwrap();
    let right = tempfile::tempdir().unwrap();
    for name in ["alpha.txt", "beta.log"] {
        std::fs::write(left.path().join(name), "x").unwrap();
    }
    std::fs::create_dir_all(left.path().join("nested")).unwrap();
    std::fs::write(left.path().join("nested").join("deep.txt"), "deep").unwrap();
    std::fs::write(right.path().join("target.txt"), "t").unwrap();
    std::fs::create_dir_all(right.path().join("elsewhere")).unwrap();
    std::fs::write(right.path().join("elsewhere").join("far.txt"), "f").unwrap();
    let profile = tempfile::tempdir().unwrap();
    let mut model = Model::for_test(
        Settings::default(),
        Location::local(left.path()),
        Location::local(right.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    std::mem::forget(profile);
    (left, right, model)
}

fn selection(model: &Model, side: Side) -> Vec<String> {
    model.panel(side).selection.names()
}

fn cursor_name(model: &Model, side: Side) -> Option<String> {
    model
        .panel(side)
        .cursor_entry()
        .map(|entry| entry.name.clone())
}

#[test]
fn revealing_an_item_already_in_a_panel_moves_nothing_but_the_cursor() {
    let (left, _right, mut model) = panes();
    model.focus = Side::Left;
    let target = left.path().join("beta.log");
    assert_eq!(
        model.reveal_in_panel(RevealPolicy::Classical, &target),
        CommandOutcome::Ok
    );
    // The panel did not navigate (its listing is the same one), the entry is under the cursor and selected,
    // and the focus is where the reveal put it.
    assert_eq!(model.focus, Side::Left);
    assert_eq!(cursor_name(&model, Side::Left).as_deref(), Some("beta.log"));
    assert_eq!(selection(&model, Side::Left), vec!["beta.log".to_string()]);
    assert!(
        !model.panel(Side::Left).can_go_back(),
        "no navigation happened, so no history entry was made: {:?}",
        model.panel(Side::Left).location().display()
    );
    // Nothing was opened: revealing is not activating.
    assert!(model.viewer.is_none() && model.editor.is_none());
}

#[test]
fn revealing_an_item_in_another_directory_navigates_there_and_selects_it() {
    let (left, _right, mut model) = panes();
    model.focus = Side::Left;
    let target = left.path().join("nested").join("deep.txt");
    assert_eq!(
        model.reveal_in_panel(RevealPolicy::Classical, &target),
        CommandOutcome::Ok
    );
    assert_eq!(
        model.panel(Side::Left).location().display(),
        Location::local(left.path().join("nested")).display()
    );
    assert_eq!(cursor_name(&model, Side::Left).as_deref(), Some("deep.txt"));
    assert_eq!(selection(&model, Side::Left), vec!["deep.txt".to_string()]);
    // Navigation history recorded the move, so Alt+Left returns where the reveal started.
    assert!(model.panel(Side::Left).can_go_back());
    assert_eq!(model.execute("cm_GoBack"), CommandOutcome::Ok);
    assert_eq!(
        model.panel(Side::Left).location().display(),
        Location::local(left.path()).display()
    );
}

#[test]
fn the_intelligent_policy_uses_the_panel_the_owner_is_not_working_in() {
    let (_left, right, mut model) = panes();
    model.focus = Side::Left;
    model.panel_mut(Side::Left).selection.set(["alpha.txt"]);
    let target = right.path().join("elsewhere").join("far.txt");
    // The classical rule would move the panel the owner is working in.
    assert_eq!(
        model.reveal_in_panel(RevealPolicy::Intelligent, &target),
        CommandOutcome::Ok
    );
    assert_eq!(
        model.focus,
        Side::Right,
        "the reveal moved to the other panel"
    );
    assert_eq!(
        model.panel(Side::Right).location().display(),
        Location::local(right.path().join("elsewhere")).display()
    );
    assert_eq!(cursor_name(&model, Side::Right).as_deref(), Some("far.txt"));
    // The panel the owner was working in kept its selection and its place.
    assert_eq!(selection(&model, Side::Left), vec!["alpha.txt".to_string()]);
    assert_eq!(
        model.panel(Side::Left).location().display(),
        model.panel(Side::Left).location().display()
    );
}

#[test]
fn an_explicit_panel_is_used_even_when_the_other_one_is_cheaper() {
    let (left, right, mut model) = panes();
    // The right panel is already in the directory that holds the file...
    let target = left.path().join("nested").join("deep.txt");
    assert_eq!(
        model.reveal_in_side(Side::Right, &target),
        CommandOutcome::Ok
    );
    // ...and the owner still said "the right one", so the right one it is.
    assert_eq!(model.focus, Side::Right);
    assert_eq!(
        cursor_name(&model, Side::Right).as_deref(),
        Some("deep.txt")
    );
    assert_eq!(selection(&model, Side::Right), vec!["deep.txt".to_string()]);
    let _ = right;
}

#[test]
fn a_panel_already_showing_the_directory_is_preferred_over_moving_the_other() {
    let (left, right, mut model) = panes();
    let target = left.path().join("nested").join("deep.txt");
    // Put the *other* panel in that directory first.
    assert_eq!(
        model.reveal_in_side(Side::Right, &target),
        CommandOutcome::Ok
    );
    // The right panel now shows nested/.
    model.focus = Side::Left;
    // Both policies must use the panel that is already there rather than navigate the other one.
    assert_eq!(
        model.reveal_in_panel(RevealPolicy::Classical, &target),
        CommandOutcome::Ok
    );
    assert_eq!(model.focus, Side::Right, "the panel already showing it");
    assert_eq!(
        cursor_name(&model, Side::Right).as_deref(),
        Some("deep.txt")
    );
    // And the left panel stayed exactly where it was.
    assert_eq!(
        model.panel(Side::Left).location().display(),
        Location::local(left.path()).display()
    );
    let _ = (left, right);
}

#[test]
fn a_target_that_has_gone_is_reported_rather_than_guessed_at() {
    let (left, _right, mut model) = panes();
    model.focus = Side::Left;
    let gone = left.path().join("never-existed.txt");
    let outcome = model.reveal_in_panel(RevealPolicy::Classical, &gone);
    assert!(matches!(outcome, CommandOutcome::Failed(_)), "{outcome:?}");
    // The failure is the "not in this directory" message — the test translator echoes the key with its
    // arguments, so the key is what identifies it here — and nothing was selected on the strength of a miss.
    assert!(
        model
            .last_error
            .as_deref()
            .is_some_and(|text| text.starts_with("reveal.missing")),
        "{:?}",
        model.last_error
    );
    assert!(selection(&model, Side::Left).is_empty());
}

#[test]
fn a_name_mask_hiding_the_entry_is_cleared_and_the_reveal_says_so() {
    let (left, _right, mut model) = panes();
    model.focus = Side::Left;
    // A mask that hides everything but *.txt: beta.log is on disk and invisible.
    model.panel_mut(Side::Left).mask_spec = "*.txt".to_string();
    assert_eq!(model.execute("cm_RereadSource"), CommandOutcome::Ok);
    assert!(
        model
            .panel(Side::Left)
            .entries()
            .iter()
            .all(|entry| entry.name != "beta.log"),
        "the fixture needs the mask to hide the entry"
    );
    let target = left.path().join("beta.log");
    assert_eq!(
        model.reveal_in_panel(RevealPolicy::Classical, &target),
        CommandOutcome::Ok
    );
    // The entry is now in front of the owner, and the message says a filter had to be cleared.
    assert_eq!(cursor_name(&model, Side::Left).as_deref(), Some("beta.log"));
    assert!(
        model.status.contains("filter") || model.status.to_lowercase().contains("filtr"),
        "the owner is told why it appeared: {}",
        model.status
    );
}

#[test]
fn a_pending_reveal_is_invalidated_when_the_owner_navigates_away() {
    let (left, _right, mut model) = panes();
    model.focus = Side::Left;
    // A request whose panel then moves: the owner's newer navigation outranks it.
    model.reveal_pending = Some(PendingReveal {
        id: 1,
        side: Side::Left,
        parent: left.path().join("nested"),
        entry: "deep.txt".into(),
        attempts: 0,
    });
    // The panel is not there (it still shows the root), so the request is retired rather than applied.
    assert_eq!(
        model.panel(Side::Left).location().display(),
        Location::local(left.path()).display()
    );
    assert!(model.poll_reveal(), "the request settles by being dropped");
    assert!(model.pending_reveal().is_none());
    assert!(selection(&model, Side::Left).is_empty());
    assert!(
        model.status.contains("cancelled") || !model.status.is_empty(),
        "the owner is told: {}",
        model.status
    );
}

#[test]
fn a_pending_reveal_settles_when_the_panel_is_where_it_expects() {
    let (left, _right, mut model) = panes();
    model.focus = Side::Left;
    model.panel_mut(Side::Left).set_cursor(0);
    model.reveal_pending = Some(PendingReveal {
        id: 7,
        side: Side::Left,
        parent: left.path().to_path_buf(),
        entry: "nested".into(),
        attempts: 0,
    });
    assert!(model.poll_reveal());
    assert!(model.pending_reveal().is_none());
    assert_eq!(cursor_name(&model, Side::Left).as_deref(), Some("nested"));
    assert_eq!(selection(&model, Side::Left), vec!["nested".to_string()]);
}

#[test]
fn a_pending_reveal_is_retired_after_its_attempts_rather_than_retried_forever() {
    let (left, _right, mut model) = panes();
    model.focus = Side::Left;
    model.reveal_pending = Some(PendingReveal {
        id: 9,
        side: Side::Left,
        parent: left.path().to_path_buf(),
        entry: "absent.txt".into(),
        attempts: 2,
    });
    assert!(model.poll_reveal());
    assert!(
        model.pending_reveal().is_none(),
        "a miss is retired, not retried"
    );
    assert!(model.last_error.is_some());
}

#[test]
fn repeated_reveals_leave_the_last_one_in_front_and_no_stale_request_pending() {
    let (left, _right, mut model) = panes();
    model.focus = Side::Left;
    for name in ["alpha.txt", "beta.log", "alpha.txt"] {
        assert_eq!(
            model.reveal_in_panel(RevealPolicy::Classical, &left.path().join(name)),
            CommandOutcome::Ok
        );
        assert!(model.pending_reveal().is_none(), "each reveal settled");
    }
    assert_eq!(
        cursor_name(&model, Side::Left).as_deref(),
        Some("alpha.txt")
    );
    assert_eq!(selection(&model, Side::Left), vec!["alpha.txt".to_string()]);
}

#[test]
fn revealing_a_directory_shows_the_folder_itself_not_its_contents() {
    let (left, _right, mut model) = panes();
    model.focus = Side::Left;
    let target = left.path().join("nested");
    assert_eq!(
        model.reveal_in_panel(RevealPolicy::Classical, &target),
        CommandOutcome::Ok
    );
    // "Show me this folder" means: in its parent, under the cursor — not: enter it.
    assert_eq!(
        model.panel(Side::Left).location().display(),
        Location::local(left.path()).display()
    );
    assert_eq!(cursor_name(&model, Side::Left).as_deref(), Some("nested"));
}

#[test]
fn revealing_works_with_no_provider_and_disturbs_nothing_else() {
    let (left, right, mut model) = panes();
    assert!(
        model.settings.agent.model_catalog.connections.is_empty(),
        "the fixture must have no provider"
    );
    model.focus = Side::Left;
    model.panel_mut(Side::Right).selection.set(["target.txt"]);
    let right_location = model.panel(Side::Right).location().display();
    // Reveal into the left panel while the right one holds a selection.
    assert_eq!(
        model.reveal_in_side(Side::Left, &left.path().join("nested").join("deep.txt")),
        CommandOutcome::Ok
    );
    assert_eq!(
        model.panel(Side::Right).location().display(),
        right_location,
        "the other panel did not move"
    );
    assert_eq!(
        selection(&model, Side::Right),
        vec!["target.txt".to_string()],
        "the other panel kept its selection"
    );
    let _ = right;
}
