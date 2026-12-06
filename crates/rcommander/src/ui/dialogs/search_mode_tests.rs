//! The search dialog's own wiring (Phase 42.3).
//!
//! `tests/intelligent_search.rs` holds the seam — what accepting a result does. This holds the part only the
//! dialog can get wrong: which mode is selected, and whether the policy that acceptance uses comes from that
//! selection instead of being decided once and forgotten. There is no worker thread here: the result list is
//! filled by hand, because streaming has its own fixtures and a tested engine.

use super::{DialogAction, search};
use crate::model::dialogs::{SearchHit, SearchMode, SearchState};
use crate::model::{Model, Panel, Side};
use egui_kittest::{Harness, kittest::Queryable};
use rc_core::config::Settings;
use rc_core::location::Location;

/// A model whose left panel is the working panel and whose right panel is elsewhere, plus a dialog state
/// holding one result that exists on disk.
fn arranged() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    Model,
    SearchState,
    String,
) {
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("kept.txt"), "kept").unwrap();
    std::fs::create_dir_all(tree.path().join("archive")).unwrap();
    let found = tree.path().join("archive").join("report-2025.md");
    std::fs::write(&found, "old").unwrap();
    let other = tempfile::tempdir().unwrap();
    std::fs::write(other.path().join("elsewhere.txt"), "elsewhere").unwrap();

    let mut model = Model::for_test(
        Settings::default(),
        Location::local(tree.path()),
        Location::local(other.path()),
    );
    model.config_dir_override = Some(tempfile::tempdir().unwrap().path().to_path_buf());
    model.left = Panel::new(Location::local(tree.path()), &model.settings);
    model.focus = Side::Left;

    let mut state = SearchState::new(tree.path().display().to_string());
    state.name_mask = "*report*".to_string();
    let shown = found.display().to_string();
    state.results = vec![SearchHit {
        path: shown.clone(),
        line: None,
        size: 3,
    }];
    (tree, other, model, state, shown)
}

/// Run the dialog once with the given mode selected and return what it asked the application to do.
fn accept(state: SearchState, model: Model, result: String) -> (DialogAction, Model) {
    let mut ui = Harness::builder().with_size([900.0, 700.0]).build_ui_state(
        |ui, (model, state, action)| {
            let outcome = search(ui, model, state);
            if outcome != DialogAction::None {
                *action = outcome;
            }
        },
        (model, state, DialogAction::None),
    );
    ui.run();
    ui.get_by_label(&result).click();
    ui.step();
    let action = ui.state().2.clone();
    let (model, _, _) = ui.into_state();
    (action, model)
}

#[test]
fn accepting_an_intelligent_result_closes_the_dialog_and_uses_the_intelligent_policy() {
    let (_tree, _other, model, mut state, result) = arranged();
    state.mode = SearchMode::Intelligent;
    let (action, model) = accept(state, model, result);
    assert_eq!(action, DialogAction::Close);
    assert_eq!(
        model.focus,
        Side::Right,
        "the dialog accepted with the classical policy, so the owner's panel kept the answer"
    );
}

#[test]
fn accepting_a_classical_result_keeps_the_panel_the_search_was_asked_from() {
    let (_tree, _other, model, state, result) = arranged();
    let (action, model) = accept(state, model, result);
    assert_eq!(action, DialogAction::Close);
    assert_eq!(model.focus, Side::Left);
}

#[test]
fn a_result_that_has_gone_leaves_the_dialog_open_and_says_so() {
    let (_tree, _other, model, mut state, result) = arranged();
    state.mode = SearchMode::Intelligent;
    std::fs::remove_file(&result).unwrap();
    let (action, model) = accept(state, model, result);
    assert_eq!(
        action,
        DialogAction::None,
        "a stale result is not a reason to close the list that is out of date"
    );
    assert!(
        model
            .last_error
            .as_deref()
            .is_some_and(|text| text.starts_with("search.result.gone")),
        "{:?}",
        model.last_error
    );
    assert_eq!(model.focus, Side::Left, "nothing navigated");
}
