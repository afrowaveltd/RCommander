//! The plugins page as a person sees it (STAB.6).
//!
//! The manifest parse and the model summary have their own tests; this one renders the page through
//! the real widget code, so what is checked is what is drawn: the credit line a plugin's own
//! metadata produces, and the switch that must keep working beside it.

use super::plugins_page;
use crate::model::Model;
use egui_kittest::{Harness, kittest::Queryable};
use rc_core::config::Settings;
use rc_core::location::Location;

/// A plugin that credits two projects, as its author would write it.
const CREDITED: &str = r#"
[plugin]
id = "notes"
name = "Notes"
version = "1.0"
description = "Every note as a folder of plain files"

[[plugin.credits]]
name = "quick-xml"
author = "Johann Tuffe"
url = "https://github.com/tafia/quick-xml"
license = "MIT"
provenance = "https://github.com/tafia/quick-xml/tree/v0.41.0"

[[plugin.credits]]
name = "chrono"
author = "chronotope"
url = "https://github.com/chronotope/chrono"

[source]
name = "Notes"
list = ["notes-index", "--json"]
key = "id"

[[source.columns]]
id = "title"
label = "Title"
field = "title"

[source.capabilities]
allow = ["view"]
"#;

/// The same plugin with no credit block at all.
fn uncredited() -> String {
    let start = CREDITED
        .find("\n[[plugin.credits]]")
        .expect("the credit block");
    let end = CREDITED.find("\n[source]").expect("the source table");
    format!("{}{}", &CREDITED[..start], &CREDITED[end..])
}

fn model_with(manifest: &str) -> (tempfile::TempDir, Model) {
    let dir = tempfile::tempdir().unwrap();
    let notes = dir.path().join("plugins").join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(notes.join("plugin.toml"), manifest).unwrap();
    let mut model = Model::for_test(
        Settings::default(),
        Location::local(dir.path()),
        Location::local(dir.path()),
    );
    model.config_dir_override = Some(dir.path().to_path_buf());
    model.load_plugins();
    assert_eq!(model.plugin_entries().len(), 1, "the fixture plugin loads");
    (dir, model)
}

fn page(model: Model) -> Harness<'static, Model> {
    let mut harness = Harness::builder()
        .with_size([900.0, 700.0])
        .build_ui_state(|ui, model: &mut Model| plugins_page(ui, model), model);
    harness.run();
    harness
}

#[test]
fn the_page_shows_each_declared_credit_as_its_own_link() {
    // The link text is the tool and who made it, and the plugin page is where a person meets it.
    let (_dir, model) = model_with(CREDITED);
    let harness = page(model);
    harness.get_by_label("quick-xml — Johann Tuffe");
    harness.get_by_label("chrono — chronotope");
    // The heading names what the row is; it is localized, so the test reads it through the model.
    let harness = page(model_with(CREDITED).1);
    let heading = harness.state().t("plugins.credits");
    harness.get_by_label(&heading);
}

#[test]
fn a_credit_states_its_licence_and_source_beside_the_link() {
    // STAB.6's record shape: licence and provenance are shown beside the credit when the plugin
    // declares them, and the second credit here declares neither, so the page adds nothing for it.
    let (_dir, model) = model_with(CREDITED);
    let harness = page(model);
    harness.get_by_label("· MIT");
    let source = format!("· {}", harness.state().t("plugins.credit.source"));
    let links = harness.query_all_by_label(&source).count();
    assert_eq!(
        links, 1,
        "only the credit that declares provenance links it"
    );
    // The source link is a second link, not a replacement for the official page.
    harness.get_by_label("quick-xml — Johann Tuffe");
}

#[test]
fn a_plugin_that_declares_no_credit_draws_no_credit_row() {
    // An empty list means "declares nothing", never "built on nothing": the page must not invent a
    // row, and must not claim the work is unattributed either.
    let (_dir, model) = model_with(&uncredited());
    assert!(model.plugin_entries()[0].credits.is_empty());
    let harness = page(model);
    harness.get_by_label("Notes");
    let heading = harness.state().t("plugins.credits");
    assert!(
        harness.query_by_label(&heading).is_none(),
        "no credit row is drawn when a plugin declares none"
    );
    assert!(
        harness
            .query_all_by_label("quick-xml — Johann Tuffe")
            .next()
            .is_none(),
        "and no credit was guessed"
    );
}

#[test]
fn the_switch_still_works_beside_the_credits() {
    // The page was restructured to carry the credit list through to the widget; this is the part
    // that would break silently if the rows were collected wrongly.
    let (_dir, model) = model_with(CREDITED);
    let mut harness = page(model);
    let label = harness.state().t("plugins.enabled");
    harness.get_by_label(&label).click();
    harness.run();
    assert_eq!(
        harness.state().settings.plugins.disabled,
        vec!["notes".to_string()],
        "the click reached the plugin it belongs to"
    );
}

/// The security page's per-target list is part of the same story: an approval names a gateway and
/// a target, so both are drawn and the narrower revoke takes back only the one that was clicked.
#[test]
fn the_security_page_names_the_gateway_of_each_approved_target() {
    use crate::model::dialogs::{OptionsState, OptionsTab};

    let (_dir, mut model) = model_with(CREDITED);
    // The same target approved through two gateways: two rows, because they are two decisions.
    model
        .policy
        .approve_scope_for_session("craft", "pdfcraft/recognize@6f1c");
    model
        .policy
        .approve_scope_for_session("craft-scratch", "pdfcraft/recognize@6f1c");
    model
        .policy
        .approve_scope_for_session("craft", "pdfcraft/export@7d2e");
    let state = OptionsState::new(&model.settings.clone(), OptionsTab::Security);
    let mut harness = Harness::builder().with_size([900.0, 900.0]).build_ui_state(
        |ui, (model, state): &mut (Model, OptionsState)| {
            super::security_page(ui, model, state);
        },
        (model, state),
    );
    harness.run();
    // Each row shows the target exactly as the tool printed it, with its gateway beside it.
    assert_eq!(
        harness
            .query_all_by_label("pdfcraft/recognize@6f1c")
            .count(),
        2,
        "one row per gateway, both drawing the same target"
    );
    harness.get_by_label("craft-scratch");
    harness.get_by_label("pdfcraft/export@7d2e");

    // Each row has its own button. Clicking the first takes back exactly the approval that row
    // stands for — the first the page draws — and leaves the other two in place, which is the
    // narrower answer this list exists to offer.
    let revoke = harness.state().0.t("agent.security.scopes.revoke");
    assert_eq!(
        harness.get_all_by_label(&revoke).count(),
        3,
        "one revoke button per approved target"
    );
    let drawn_first = harness
        .state()
        .0
        .policy()
        .scope_approvals()
        .next()
        .map(|key| (key.server.clone(), key.scope.clone()))
        .expect("an approval to draw");
    harness
        .get_all_by_label(&revoke)
        .next()
        .expect("a button")
        .click();
    harness.run();
    let (model, _) = harness.state();
    assert!(
        !model
            .policy()
            .is_scope_approved(&drawn_first.0, &drawn_first.1),
        "the clicked row's target is revoked ({drawn_first:?})"
    );
    let left: Vec<(String, String)> = model
        .policy()
        .scope_approvals()
        .map(|key| (key.server.clone(), key.scope.clone()))
        .collect();
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(
        left.iter()
            .any(|(server, scope)| server == "craft-scratch" && scope == "pdfcraft/recognize@6f1c"),
        "the other gateway's approval of the same target stays: {left:?}"
    );
    assert!(
        left.iter()
            .any(|(server, scope)| server == "craft" && scope != &drawn_first.1),
        "and so does the other target of the same gateway: {left:?}"
    );
}
