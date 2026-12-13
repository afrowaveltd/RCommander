//! Intelligent search and acceptance, end to end (Phase 42.3).
//!
//! The discovery engine has its own fixtures in `rc_core::discovery`; the reveal policies have theirs. What
//! is tested here is the seam between them that only the application can get wrong: a search that streams
//! while the owner keeps working, an accepted result that reveals through the intelligent policy, a result
//! that has disappeared between discovery and acceptance, and repeated acceptance without stale navigation.
//!
//! No provider is configured anywhere: intelligent search is a deterministic walk, and the word describes
//! its behaviour rather than a dependency.

use rc_core::config::Settings;
use rc_core::location::Location;
use rcommander::model::dialogs::{SearchMode, SearchState};
use rcommander::model::{CommandOutcome, Model, Side};

/// A model over a temporary tree, with no provider at all.
fn searchable() -> (tempfile::TempDir, tempfile::TempDir, Model) {
    let tree = tempfile::tempdir().unwrap();
    for (name, body) in [
        ("report.md", "root report"),
        ("report-notes.txt", "notes"),
        ("appendix-report.md", "appendix"),
    ] {
        std::fs::write(tree.path().join(name), body).unwrap();
    }
    std::fs::create_dir_all(tree.path().join("archive")).unwrap();
    std::fs::write(tree.path().join("archive").join("report-2025.md"), "old").unwrap();
    let other = tempfile::tempdir().unwrap();
    std::fs::write(other.path().join("kept.txt"), "kept").unwrap();
    let profile = tempfile::tempdir().unwrap();
    let mut model = Model::for_test(
        Settings::default(),
        Location::local(tree.path()),
        Location::local(other.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    std::mem::forget(profile);
    (tree, other, model)
}

fn state(root: &std::path::Path, mask: &str, mode: SearchMode) -> SearchState {
    SearchState {
        root: root.to_string_lossy().into_owned(),
        name_mask: mask.to_string(),
        mode,
        ..SearchState::new(root.to_string_lossy().into_owned())
    }
}

/// Run a search to completion, returning its hits in the order they were delivered.
fn run(state: &SearchState) -> Vec<String> {
    let mut job = rcommander::model::search::SearchJob::spawn(state).expect("a search starts");
    while job.poll() {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    job.hits.iter().map(|hit| hit.path.clone()).collect()
}

#[test]
fn intelligent_search_discovers_matching_names_and_reports_no_results_honestly() {
    let (tree, _other, _model) = searchable();
    let hits = run(&state(tree.path(), "*report*", SearchMode::Intelligent));
    assert_eq!(
        hits.len(),
        4,
        "three in the root, one in the subdirectory: {hits:?}"
    );
    assert!(hits.iter().all(|path| path.contains("report")));
    // A mask that matches nothing is an empty result, not a failure.
    let none = run(&state(
        tree.path(),
        "*nothing-here*",
        SearchMode::Intelligent,
    ));
    assert!(none.is_empty());
}

#[test]
fn an_extension_mask_narrows_the_same_walk() {
    let (tree, _other, _model) = searchable();
    let hits = run(&state(tree.path(), "*.md", SearchMode::Intelligent));
    assert_eq!(hits.len(), 3, "{hits:?}");
    assert!(hits.iter().all(|path| path.ends_with(".md")));
}

#[test]
fn intelligent_search_does_not_move_a_panel_or_take_the_focus() {
    let (tree, _other, mut model) = searchable();
    model.focus = Side::Left;
    let left = model.panel(Side::Left).location().display();
    let right = model.panel(Side::Right).location().display();
    let _hits = run(&state(tree.path(), "*report*", SearchMode::Intelligent));
    // Discovery is information. Receiving it is not navigation, so neither panel moved and the focus is
    // where it was.
    assert_eq!(model.focus, Side::Left);
    assert_eq!(model.panel(Side::Left).location().display(), left);
    assert_eq!(model.panel(Side::Right).location().display(), right);
    assert!(model.pending_reveal().is_none());
}

#[test]
fn the_mode_decides_which_panel_accepts_the_result() {
    // The regression this holds: the dialog used to accept every result with the classical policy, so an
    // intelligent search put its answer in the panel the owner was working in — which is the one thing the
    // intelligent policy exists to avoid.
    let nested = |tree: &tempfile::TempDir| tree.path().join("archive").join("report-2025.md");

    let (tree, _other, mut classical) = searchable();
    classical.focus = Side::Left;
    assert_eq!(
        classical.accept_search_result(SearchMode::Classical, &nested(&tree)),
        CommandOutcome::Ok
    );
    assert_eq!(
        classical.focus,
        Side::Left,
        "classical keeps the panel the search was asked from"
    );

    let (tree, _other, mut intelligent) = searchable();
    intelligent.focus = Side::Left;
    assert_eq!(
        intelligent.accept_search_result(SearchMode::Intelligent, &nested(&tree)),
        CommandOutcome::Ok
    );
    assert_eq!(
        intelligent.focus,
        Side::Right,
        "intelligent keeps the owner's place"
    );
}

#[test]
fn accepting_an_intelligent_result_reveals_it_in_the_panel_the_owner_is_not_working_in() {
    let (tree, _other, mut model) = searchable();
    model.focus = Side::Left;
    model.panel_mut(Side::Left).selection.set(["report.md"]);
    let target = tree.path().join("archive").join("report-2025.md");
    // Accepting a result goes through the seam the dialog itself calls, so the policy under test is the
    // policy a person gets.
    assert_eq!(
        model.accept_search_result(SearchMode::Intelligent, &target),
        CommandOutcome::Ok
    );
    assert_eq!(model.focus, Side::Right, "the panel the owner was not in");
    assert_eq!(
        model.panel(Side::Right).location().display(),
        Location::local(tree.path().join("archive")).display()
    );
    assert_eq!(
        model.panel(Side::Right).selection.names(),
        vec!["report-2025.md".to_string()]
    );
    // And the panel they were working in kept its selection.
    assert_eq!(
        model.panel(Side::Left).selection.names(),
        vec!["report.md".to_string()]
    );
}

#[test]
fn a_result_that_disappeared_before_acceptance_is_reported_rather_than_revealed() {
    let (tree, _other, mut model) = searchable();
    let target = tree.path().join("report-notes.txt");
    assert_eq!(
        model.accept_search_result(SearchMode::Intelligent, &target),
        CommandOutcome::Ok
    );
    // The file goes between discovery and a second acceptance.
    let before = model.panel(Side::Left).location().display();
    std::fs::remove_file(&target).unwrap();
    let outcome = model.accept_search_result(SearchMode::Intelligent, &target);
    assert!(matches!(outcome, CommandOutcome::Failed(_)), "{outcome:?}");
    assert!(
        model
            .last_error
            .as_deref()
            .is_some_and(|text| text.starts_with("search.result.gone")),
        "{:?}",
        model.last_error
    );
    // And nothing moved: a result that is gone is not a reason to navigate anywhere.
    assert!(
        model.pending_reveal().is_none(),
        "no request was left behind"
    );
    assert_eq!(model.panel(Side::Left).location().display(), before);
}

#[test]
fn accepting_several_results_in_a_row_leaves_the_last_one_in_front_with_no_stale_request() {
    let (tree, _other, mut model) = searchable();
    model.focus = Side::Left;
    for name in ["report.md", "report-notes.txt", "appendix-report.md"] {
        assert_eq!(
            model.accept_search_result(SearchMode::Intelligent, &tree.path().join(name)),
            CommandOutcome::Ok
        );
        assert!(model.pending_reveal().is_none(), "each acceptance settled");
    }
    let side = model.focus;
    assert_eq!(
        model
            .panel(side)
            .cursor_entry()
            .map(|entry| entry.name.clone())
            .as_deref(),
        Some("appendix-report.md"),
        "the last accepted result is the one in front"
    );
    assert_eq!(
        model.panel(side).selection.names(),
        vec!["appendix-report.md".to_string()]
    );
}

#[test]
fn accepting_a_result_already_visible_does_not_reload_the_panel() {
    let (tree, _other, mut model) = searchable();
    model.focus = Side::Left;
    let target = tree.path().join("report.md");
    // The panel is already showing the entry, so acceptance is a cursor move and nothing else: no load, and
    // therefore no history entry to go back through.
    assert_eq!(
        model.accept_search_result(SearchMode::Classical, &target),
        CommandOutcome::Ok
    );
    assert_eq!(
        model.panel(Side::Left).selection.names(),
        vec!["report.md".to_string()]
    );
    assert!(
        !model.panel(Side::Left).can_go_back(),
        "accepting a visible entry recorded history"
    );
    // A result in a directory the panel is not showing does load it, and does record it.
    let nested = tree.path().join("archive").join("report-2025.md");
    assert_eq!(
        model.accept_search_result(SearchMode::Classical, &nested),
        CommandOutcome::Ok
    );
    assert_eq!(
        model.panel(Side::Left).selection.names(),
        vec!["report-2025.md".to_string()]
    );
    assert!(
        model.panel(Side::Left).can_go_back(),
        "navigating to the parent was not recorded"
    );
}

#[test]
fn a_classical_search_and_an_intelligent_search_read_the_same_tree_differently() {
    let (tree, _other, _model) = searchable();
    // The classical engine is unchanged: the same mask, the same walk, unranked.
    let classical = run(&state(tree.path(), "*report*", SearchMode::Classical));
    assert_eq!(classical.len(), 4);
    // The intelligent engine reports the same set through the discovery walk.
    let intelligent = run(&state(tree.path(), "*report*", SearchMode::Intelligent));
    let mut a = classical.clone();
    let mut b = intelligent.clone();
    a.sort();
    b.sort();
    assert_eq!(a, b, "two engines, one answer");
}

#[test]
fn a_content_search_stays_classical_because_there_is_no_ranked_equivalent() {
    let (tree, _other, _model) = searchable();
    let mut content_state = state(tree.path(), "*.*", SearchMode::Intelligent);
    content_state.content = "appendix".to_string();
    // The intelligent mode does not pretend to rank content matches: the classical engine answers, and the
    // line it found is reported the way that engine reports it.
    let mut job =
        rcommander::model::search::SearchJob::spawn(&content_state).expect("a search starts");
    while job.poll() {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(job.hits.len(), 1, "{:?}", job.hits);
    assert!(job.hits[0].line.is_some(), "the matching line is kept");
}

#[test]
fn the_whole_intelligent_path_works_with_no_provider_configured() {
    let (tree, _other, mut model) = searchable();
    assert!(model.settings.agent.model_catalog.connections.is_empty());
    let hits = run(&state(tree.path(), "*report*", SearchMode::Intelligent));
    assert!(!hits.is_empty());
    let target = std::path::PathBuf::from(&hits[0]);
    if target.exists() {
        assert_eq!(
            model.accept_search_result(SearchMode::Intelligent, &target),
            CommandOutcome::Ok
        );
    }
}

#[test]
fn a_cancelled_search_stops_and_delivers_only_real_results() {
    let (tree, _other, _model) = searchable();
    let job = rcommander::model::search::SearchJob::spawn(&state(
        tree.path(),
        "*report*",
        SearchMode::Intelligent,
    ))
    .expect("a search starts");
    job.cancel();
    let (hits, _scanned) = job.wait();
    // What a cancelled search delivers is what it had already found — the search dialog shows those
    // results and says why it stopped, and `cargo test -p rcommander --lib` pins the same rule with
    // `a_cancelled_search_stops_quickly`. So the promise is not "nothing": it is that cancelling
    // ends the walk, invents nothing, and repeats nothing.
    let mut seen: Vec<&str> = hits.iter().map(|hit| hit.path.as_str()).collect();
    let delivered = seen.len();
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), delivered, "a result was delivered twice");
    assert!(
        delivered <= 4,
        "a cancelled search delivered more than the fixture holds: {hits:?}"
    );
    for hit in &hits {
        assert!(
            std::path::Path::new(&hit.path).starts_with(tree.path()),
            "a result came from outside the searched tree: {hit:?}"
        );
    }
}
