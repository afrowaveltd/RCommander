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

/// 2C.1: proposal review and grant UI redact credentials and never expose hidden values.
#[test]
fn credential_bearing_values_are_masked_in_the_owner_review_display() {
    use super::{config_value_display, mask_sensitive_text};
    use rc_runtime::configuration::ConfigValue;

    let masked = mask_sensitive_text(
        "endpoint https://alice:hunter2@example.invalid:8443/v1?token=fixture-secret#frag ready",
    );
    assert_eq!(masked, "endpoint https://example.invalid:8443/v1 ready");
    assert!(!masked.contains("alice"));
    assert!(!masked.contains("hunter2"));
    assert!(!masked.contains("fixture-secret"));

    let (_dir, model) = model_with(CREDITED);
    assert_eq!(
        config_value_display(
            &model,
            &ConfigValue::SecretStatus {
                configured: true,
                unlocked: false,
            }
        ),
        model.t("agent.proposals.secret.configured"),
        "a configured secret never renders a value"
    );
    assert_eq!(
        config_value_display(&model, &ConfigValue::text("https://u:p@host.invalid/x?k=v")),
        "https://host.invalid/x"
    );
}

/// 2C.1: the Security page draws existing scoped grants, the progressive grant form and a
/// pending agent proposal without panicking or showing any credential.
#[test]
fn security_page_lists_scoped_grants_and_agent_repair_proposals() {
    use crate::model::dialogs::{OptionsState, OptionsTab};
    use rc_core::providers::{ProviderConnection, ProviderKind};

    let dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut settings = Settings {
        language: "en".into(),
        ..Settings::default()
    };
    settings
        .agent
        .model_catalog
        .connections
        .push(ProviderConnection {
            id: "ollama-broken".into(),
            kind: ProviderKind::Ollama,
            base_url: "not-a-valid-url".into(),
            ..ProviderConnection::default()
        });
    let mut model = Model::for_test(
        settings,
        Location::local(workspace.path()),
        Location::local(workspace.path()),
    );
    model.config_dir_override = Some(dir.path().to_path_buf());
    model
        .grant_agent_tool_scope(&crate::model::agent_provider_tools::AgentToolGrantRequest {
            permissions: vec![rc_core::agent_tools::AgentToolPermission::ProviderRepairPropose],
            any_connection: false,
            connections: vec!["ollama-broken".into()],
            any_agent: false,
            agents: vec!["chat".into()],
            expires: Some(chrono::Local::now().timestamp() + 3600),
            label: "owner scoped repair".into(),
        })
        .expect("scoped grant");
    let response = model.call_provider_agent_tool(
        rc_runtime::agent_provider_tools::ProviderAgentTool::ProposeRepair,
        &serde_json::json!({ "connection": "ollama-broken", "kind": "fix_endpoint" }),
    );
    assert_eq!(response["status"], "ok", "{response}");
    assert!(!model.agent_repair_proposals().is_empty());
    let state = OptionsState::new(&model.settings.clone(), OptionsTab::Security);
    let mut harness = Harness::builder()
        .with_size([950.0, 8000.0])
        .build_ui_state(
            |ui, (model, state): &mut (Model, OptionsState)| {
                super::security_page(ui, model, state);
            },
            (model, state),
        );
    harness.run();
    harness.get_by_label("agent.proposals.title");
    harness.get_by_label("agent.tools.grant.title");
    // The existing grant header names its permission, connection scope and status.
    assert!(
        harness
            .query_all_by_label_contains("ollama-broken")
            .next()
            .is_some(),
        "the grant/proposal names the scoped connection"
    );
    assert!(
        harness
            .query_all_by_label_contains("agent.proposals.state.pending")
            .next()
            .is_some(),
        "the pending proposal shows its state"
    );
    // Progressive disclosure: opening the form reveals the explicit scope choices.
    harness.get_by_label("agent.tools.grant.title").click();
    harness.run();
    harness.get_by_label("agent.tools.grant.connections");
    harness.get_by_label("agent.tools.grant.agents");
    harness.get_by_label("agent.tools.grant.advanced");
    // Review details, approve and apply, then revert the applied change through the page,
    // before creating another grant (a settings change would make the proposal stale).
    harness
        .query_all_by_label_contains("agent.proposals.state.pending")
        .next()
        .expect("pending proposal header")
        .click();
    harness.run();
    harness.get_by_label("agent.proposals.approve").click();
    harness.run();
    let (model, _) = harness.state();
    let applied = model.agent_repair_proposals();
    assert!(matches!(
        applied[0].state,
        rc_runtime::agent_provider_tools::AgentProposalState::Applied { .. }
    ));
    let connection = model
        .settings
        .agent
        .model_catalog
        .connections
        .iter()
        .find(|connection| connection.id == "ollama-broken")
        .unwrap();
    assert_eq!(connection.base_url, "http://127.0.0.1:11434");
    harness.get_by_label("agent.proposals.revert").click();
    harness.run();
    let (model, _) = harness.state();
    let reverted = model
        .settings
        .agent
        .model_catalog
        .connections
        .iter()
        .find(|connection| connection.id == "ollama-broken")
        .unwrap();
    assert_eq!(reverted.base_url, "not-a-valid-url");
    assert!(matches!(
        model.agent_repair_proposals()[0].state,
        rc_runtime::agent_provider_tools::AgentProposalState::Reverted
    ));
    // Select one permission, one connection and one agent, then create the grant.
    harness
        .get_by_label("agent.tools.permission.inventory")
        .click();
    harness
        .get_by_label("ollama-broken (ollama-broken)")
        .click();
    harness
        .get_by_label("agent.tools.agent.chat (chat)")
        .click();
    harness.get_by_label("agent.tools.grant.create").click();
    harness.run();
    let created = harness
        .state()
        .0
        .agent_tool_grants()
        .into_iter()
        .find(|grant| {
            grant
                .permissions
                .contains(&rc_core::agent_tools::AgentToolPermission::ProviderInventory)
        })
        .expect("the form created the scoped grant");
    assert_eq!(created.connections, vec!["ollama-broken".to_string()]);
    assert_eq!(created.agents, vec!["chat".to_string()]);
    assert!(!created.allow_any_connection && !created.allow_any_agent);
    assert!(!created.revoked);
    // Nothing in the rendered page exposes credential-like fragments.
    assert!(
        harness
            .query_all_by_label_contains("hunter2")
            .next()
            .is_none()
    );
}
