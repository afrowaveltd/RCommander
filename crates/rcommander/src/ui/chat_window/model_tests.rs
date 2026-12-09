//! The model selector in the chat surface (Phase 43.1).
//!
//! The selector exists because the owner could not tell which provider was about to answer, and had to
//! open a settings page to find out. So the fixtures here drive the rendered chat surface — not the
//! model behind it — and check what a person can actually see and press.

use super::*;
use crate::model::chat_recovery::ModelSelection;
use egui_kittest::{Harness, kittest::Queryable};
use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile, RoutingPreference};
use rc_core::providers::{ProviderConnection, ProviderKind};

/// A routed application: two on-device providers, the first the owner's preference.
fn routed(dir: &std::path::Path) -> Model {
    let connection = |id: &str, kind: ProviderKind, url: &str| ProviderConnection {
        id: id.into(),
        kind,
        base_url: url.into(),
        ..ProviderConnection::default()
    };
    let model_of = |id: &str, connection: &str, name: &str| ModelProfile {
        id: id.into(),
        connection_id: connection.into(),
        model_id: name.into(),
        enabled: true,
        local: true,
        capabilities: [Capability::Text].into_iter().collect(),
        ..ModelProfile::default()
    };
    let mut settings = Settings::default();
    settings.agent.model_catalog = ModelCatalog {
        connections: vec![
            connection("strata", ProviderKind::Strata, "http://127.0.0.1:18434"),
            connection("ollama", ProviderKind::Ollama, "http://127.0.0.1:18435"),
        ],
        models: vec![
            model_of("strata-model", "strata", "qwen3:8b"),
            model_of("ollama-model", "ollama", "llama3:8b"),
        ],
        routes: vec![RoutingPreference {
            task: "chat".into(),
            model_ids: vec!["strata-model".into(), "ollama-model".into()],
            ..RoutingPreference::default()
        }],
        ..ModelCatalog::default()
    };
    let mut model = Model::for_test(settings, Location::local(dir), Location::local(dir));
    model.config_dir_override = Some(dir.to_path_buf());
    model
}

fn harness(
    language: &str,
    embedded: bool,
) -> (tempfile::TempDir, Harness<'static, (Model, ChatUi)>) {
    let dir = tempfile::tempdir().unwrap();
    let mut model = routed(dir.path());
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    model.strings = Box::new(crate::i18n::TranslatorStrings::discover(
        &locale_dir,
        language,
    ));
    let harness = Harness::builder()
        .allow_missing_glyphs()
        .with_max_steps(32)
        .build_ui_state(
            move |ui, (model, chat)| {
                model.poll_chat();
                model.poll_local_service();
                if embedded {
                    pane(ui, model, chat, &Palette::light(), crate::Side::Right);
                } else {
                    show(ui.ctx(), model, chat, &Palette::light(), ui.max_rect());
                }
            },
            (model, ChatUi::default()),
        );
    (dir, harness)
}

#[test]
fn detaching_the_chat_reveals_the_panel_and_keeps_the_composer() {
    let (_dir, mut ui) = harness("en", true);
    ui.ctx.set_embed_viewports(false);
    let model = &mut ui.state_mut().0;
    model.set_panel_chat(crate::Side::Right, true);
    model.set_model_selection(ModelSelection::Only("ollama-model".into()));
    model.chat().input = "Unsent draft".into();
    model.chat().push(Speaker::User, "Previous question");
    ui.run();
    ui.get_by_label("Open chat in a separate window").click();
    ui.run();

    let model = &mut ui.state_mut().0;
    assert!(!model.panel_shows_chat(crate::Side::Right));
    assert!(!model.show_chat_panel);
    assert_eq!(model.chat().input, "Unsent draft");
    assert_eq!(model.chat().lines.last().unwrap().text, "Previous question");
    assert_eq!(
        model.model_selection(),
        ModelSelection::Only("ollama-model".into())
    );
}

#[test]
fn the_chat_surface_offers_the_route_and_the_catalogue_with_their_providers() {
    for (language, embedded) in [("en", false), ("cs", true), ("ar", true)] {
        let (_dir, mut ui) = harness(language, embedded);
        ui.run();
        // The selector is on the surface and names itself, so it can be reached by a screen reader and
        // by the keyboard rather than only by the pointer.
        let caption = ui.state().0.t("ai.chat.provider");
        ui.get_by_label(&caption).click();
        ui.run();
        // It opens onto the owner's own order, and the route itself is always the first entry.
        let automatic = ui.state().0.t("ai.model.automatic");
        ui.get_by_label(&automatic);
        let listed = ui.state_mut().0.selectable_models();
        assert_eq!(
            listed
                .iter()
                .map(|entry| entry.model.as_str())
                .collect::<Vec<_>>(),
            ["strata-model", "ollama-model"],
            "{language}: the route order, as the selector shows it"
        );
        assert!(
            ui.query_all_by_label_contains("Strata").next().is_some(),
            "{language}"
        );
    }
}

#[test]
fn choosing_a_model_in_the_chat_surface_binds_the_conversation_to_it() {
    let (_dir, mut ui) = harness("en", false);
    ui.run();
    let caption = ui.state().0.t("ai.chat.provider");
    ui.get_by_label(&caption).click();
    ui.run();
    ui.query_all_by_label_contains("Ollama")
        .next()
        .unwrap()
        .click();
    ui.run();
    assert_eq!(
        ui.state().0.model_selection(),
        ModelSelection::Only("ollama-model".into()),
        "the selector chose the second model of the route"
    );
    let fallback = ui.state().0.t("ai.chat.allow_fallback");
    ui.get_by_label(&fallback).click();
    ui.run();
    assert_eq!(
        ui.state().0.model_selection(),
        ModelSelection::Prefer("ollama-model".into()),
        "fallback is opt-in"
    );
    // And the saved route is untouched: this is a choice about the conversation.
    assert_eq!(
        ui.state()
            .0
            .settings
            .agent
            .model_catalog
            .routes
            .iter()
            .find(|route| route.task == "chat")
            .map(|route| route.model_ids.clone()),
        Some(vec!["strata-model".into(), "ollama-model".into()]),
        "a session choice must not rewrite the owner's routing"
    );
}

#[test]
fn automatic_puts_the_route_back() {
    let (_dir, mut ui) = harness("en", false);
    ui.run();
    ui.state_mut()
        .0
        .set_model_selection(ModelSelection::Only("ollama-model".into()));
    ui.run();
    // The first entry of the popup is the route itself, and it is always available.
    let caption = ui.state().0.t("ai.chat.provider");
    ui.get_by_label(&caption).click();
    ui.run();
    let automatic = ui.state().0.t("ai.model.automatic");
    ui.get_by_label(&automatic).click();
    ui.run();
    assert_eq!(
        ui.state().0.model_selection(),
        ModelSelection::Automatic,
        "automatic is always available, and is what the route means"
    );
}

#[test]
fn the_recovery_in_progress_is_visible_where_the_question_is() {
    let (_dir, mut ui) = harness("en", false);
    ui.run();
    // A recovery the model reports is drawn in the chat surface, naming the provider.
    let attempt = ui
        .state()
        .0
        .attempt_for("strata-model")
        .expect("the catalogue resolves this model");
    ui.state_mut().0.chat_recovery = Some(crate::model::chat_recovery::ChatRecovery {
        request: crate::model::local_service::PendingRestart::new("strata", "a question"),
        preferred: attempt.clone(),
        current: attempt,
        stage: crate::model::chat_recovery::RecoveryStage::Starting,
        evidence: None,
        steps: Vec::new(),
        alternatives: Vec::new(),
        resumed_once: false,
    });
    ui.run();
    let line = ui.state().0.tf(
        "recovery.line",
        &[
            ("engine", "Strata"),
            ("stage", &ui.state().0.t("recovery.stage.starting")),
        ],
    );
    assert!(
        ui.query_all_by_label(&line).next().is_some(),
        "the recovery sentence is on the chat surface: {line}"
    );
}
