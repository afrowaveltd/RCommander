use super::{DialogAction, WorkspaceReviewState, workspace_review};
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
