use super::{DialogAction, WorkspaceReviewState, transfer_preview, workspace_review};
use crate::model::dialogs::TransferPreviewState;
use crate::model::{CommandOutcome, Model, Panel, Side};
use egui_kittest::{Harness, kittest::Queryable};
use rc_core::{config::Settings, location::Location};

#[test]
fn applying_the_workspace_review_obeys_the_displayed_file_selection() {
    let profile = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let alpha = folder.path().join("alpha.txt");
    let beta = folder.path().join("beta.txt");
    std::fs::write(&alpha, "old A\r\n").unwrap();
    std::fs::write(&beta, "old B\r\n").unwrap();
    let mut model = Model::for_test(
        Settings::default(),
        Location::local(folder.path()),
        Location::local(folder.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    model.left = Panel::new(Location::local(folder.path()), &model.settings);
    model.left.selection.toggle("alpha.txt");
    model.left.selection.toggle("beta.txt");
    model.focus = Side::Left;
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    for file in &model.workspace().unwrap().files {
        std::fs::write(&file.copy, format!("proposed {}\r\n", file.relative)).unwrap();
    }

    let mut review = model.review_workspace();
    review
        .items
        .iter_mut()
        .find(|row| row.relative == "beta.txt")
        .unwrap()
        .approved = false;
    let label = model.tf("workspace.review.apply", &[("count", "1")]);
    let mut ui = Harness::builder()
        .with_size([1100.0, 800.0])
        .build_ui_state(
            |ui, (model, review, action)| {
                let outcome = workspace_review(ui, model, review);
                if outcome != DialogAction::None {
                    *action = outcome;
                }
            },
            (model, WorkspaceReviewState::new(review), DialogAction::None),
        );
    ui.run();
    ui.get_by_label(&label).click();
    ui.step();
    assert_eq!(ui.state().2, DialogAction::Close, "{}", ui.state().1.status);
    assert_eq!(
        std::fs::read_to_string(alpha).unwrap(),
        "proposed alpha.txt\r\n"
    );
    assert_eq!(std::fs::read_to_string(beta).unwrap(), "old B\r\n");
}

/// The shell check is a program, so it needs its own approval before it runs.
///
/// Unix only for the moment: the offered checks are the ones this build ships with, and a
/// PowerShell row is still pending (see ImplementationStatus).
#[cfg(unix)]
#[test]
fn a_program_check_runs_only_after_its_own_second_approval() {
    let profile = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let script = folder.path().join("deploy.sh");
    std::fs::write(&script, "echo one\n").unwrap();
    // Without the parser there is nothing to approve, and the test would be about nothing.
    let offered = matches!(
        rc_core::validate::plan(&script),
        rc_core::validate::ValidationPlan::External(_)
    );
    if !offered {
        eprintln!("no shell parser on this system; the approval path cannot be exercised");
        return;
    }
    let mut model = Model::for_test(
        Settings::default(),
        Location::local(folder.path()),
        Location::local(folder.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    model.left = Panel::new(Location::local(folder.path()), &model.settings);
    model.left.selection.toggle("deploy.sh");
    model.focus = Side::Left;
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    let copy = model.workspace().unwrap().files[0].copy.clone();
    std::fs::write(&copy, "echo two\n").unwrap();
    let review = model.review_workspace();
    assert_eq!(review.approved().len(), 1);

    let mut ui = Harness::builder()
        .with_size([1100.0, 800.0])
        .build_ui_state(
            |ui, (model, review, action)| {
                let outcome = workspace_review(ui, model, review);
                if outcome != DialogAction::None {
                    *action = outcome;
                }
            },
            (model, WorkspaceReviewState::new(review), DialogAction::None),
        );
    ui.run();
    // First click: the review shows what would run and asks for approval. Nothing has run yet.
    ui.get_by_label("workspace.validate.run").click();
    ui.step();
    let pending = ui
        .state()
        .1
        .pending
        .clone()
        .expect("the command is shown before it runs");
    assert!(
        pending.command().unwrap_or_default().contains("bash"),
        "{:?}",
        pending.command()
    );
    assert!(
        ui.state().1.validation.is_empty(),
        "asking for a check must not run it"
    );
    // Declining leaves nothing behind and runs nothing.
    ui.get_by_label("workspace.validate.decline").click();
    ui.step();
    assert!(ui.state().1.pending.is_none());
    assert!(ui.state().1.validation.is_empty());
    // Approving runs it.
    ui.get_by_label("workspace.validate.run").click();
    ui.step();
    ui.get_by_label("workspace.validate.confirm").click();
    ui.step();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while ui.state().1.validation.is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the check must finish: {:?}",
            ui.state().1.job
        );
        ui.step();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let record = ui
        .state()
        .1
        .validation
        .values()
        .next()
        .expect("a recorded check")
        .clone();
    assert!(record.outcome.is_passed(), "{:?}", record.outcome);
    assert_eq!(
        record.version,
        ui.state().1.review.items[0].copy_version.clone().unwrap(),
        "the record names the candidate it read"
    );
    // The candidate is untouched by checking it, and the original is untouched by all of this.
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), "echo two\n");
    assert_eq!(std::fs::read_to_string(&script).unwrap(), "echo one\n");
}

/// A broken candidate must show up as a failure, and a type nothing checks must say so rather
/// than look validated.
#[test]
fn a_failed_parse_is_not_a_pass_and_an_unchecked_type_says_why() {
    let profile = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let data = folder.path().join("data.json");
    std::fs::write(&data, "{\"a\": 1}\n").unwrap();
    std::fs::write(folder.path().join("notes.txt"), "plain text\n").unwrap();
    let mut model = Model::for_test(
        Settings::default(),
        Location::local(folder.path()),
        Location::local(folder.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    model.left = Panel::new(Location::local(folder.path()), &model.settings);
    model.left.selection.toggle("data.json");
    model.left.selection.toggle("notes.txt");
    model.focus = Side::Left;
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    // The agent breaks the JSON and leaves the text alone.
    for file in &model.workspace().unwrap().files {
        if file.relative == "data.json" {
            std::fs::write(&file.copy, "{\"a\": 1,}\n").unwrap();
        } else {
            std::fs::write(&file.copy, "plain text, edited\n").unwrap();
        }
    }
    let review = model.review_workspace();
    let mut item_order: Vec<String> = review
        .items
        .iter()
        .filter(|item| item.changed())
        .map(|item| item.relative.clone())
        .collect();
    item_order.sort();
    assert_eq!(item_order, vec!["data.json", "notes.txt"]);

    let mut ui = Harness::builder()
        .with_size([1100.0, 800.0])
        .build_ui_state(
            |ui, (model, review, action)| {
                let outcome = workspace_review(ui, model, review);
                if outcome != DialogAction::None {
                    *action = outcome;
                }
            },
            (model, WorkspaceReviewState::new(review), DialogAction::None),
        );
    ui.run();
    // The JSON candidate is the first row: check it and watch the parse fail.
    ui.get_by_label("workspace.validate.run").click();
    ui.step();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while ui.state().1.validation.is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the in-process check must finish"
        );
        ui.step();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let first = ui.state().1.validation.values().next().cloned().unwrap();
    assert!(
        matches!(first.outcome, rc_core::validate::Outcome::Failed { .. }),
        "a broken candidate is a failure, not a pass: {:?}",
        first.outcome
    );
    // The text file has no check at all, and the review says so instead of offering a button.
    // Select the text file (the label with the same accessible name as its tick box is the
    // selection, so the row is chosen directly rather than through a pointer click).
    let text_row = ui
        .state()
        .1
        .review
        .items
        .iter()
        .position(|item| item.relative == "notes.txt")
        .expect("the text file is listed");
    ui.state_mut().1.selected = text_row;
    ui.run();
    assert!(
        ui.query_all_by_label("workspace.validate.unsupported")
            .next()
            .is_some(),
        "an unsupported type is stated, not silently skipped"
    );
    assert!(
        ui.query_all_by_label("workspace.validate.run")
            .next()
            .is_none(),
        "nothing is offered for a type with no check"
    );
}

#[test]
fn transfer_preview_dialog_shows_the_destination_and_cancel_preserves_the_draft() {
    let profile = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let mut model = Model::for_test(
        Settings::default(),
        Location::local(folder.path()),
        Location::local(folder.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    model.settings.agent.model_catalog = rc_core::model_catalog::ModelCatalog {
        connections: vec![rc_core::providers::ProviderConnection {
            id: "default".into(),
            kind: rc_core::providers::ProviderKind::Ollama,
            base_url: "http://127.0.0.1:11434".into(),
            enabled: true,
            ..rc_core::providers::ProviderConnection::default()
        }],
        models: vec![rc_core::model_catalog::ModelProfile {
            id: "tiny".into(),
            connection_id: "default".into(),
            model_id: "tiny:1b".into(),
            enabled: true,
            local: true,
            context_tokens: Some(32_768),
            ..rc_core::model_catalog::ModelProfile::default()
        }],
        ..rc_core::model_catalog::ModelCatalog::default()
    };
    model
        .chat()
        .push(crate::model::chat::Speaker::User, "Původní otázka");
    model.chat().input = "Další otázka".into();
    assert_eq!(model.preview_chat_transfer(), CommandOutcome::Ok);
    let target = model.pending_transfer().unwrap().target_label.clone();
    let full = model.t("transfer.preview.full");
    let approve = model.t("transfer.preview.approve");
    let cancel = model.t("transfer.preview.cancel");
    let mut ui = Harness::builder().with_size([900.0, 600.0]).build_ui_state(
        |ui, (model, state, action)| {
            let outcome = transfer_preview(ui, model, state);
            if outcome != DialogAction::None {
                *action = outcome;
            }
        },
        (model, TransferPreviewState::default(), DialogAction::None),
    );
    ui.run();
    ui.get_by_label(&target);
    ui.get_by_label(&full);
    ui.get_by_label(&approve);
    ui.get_by_label(&cancel).click();
    ui.step();
    assert_eq!(ui.state().2, DialogAction::Close);
    assert!(ui.state().0.pending_transfer().is_none());
    assert_eq!(ui.state().0.chat_session.input, "Další otázka");
}
