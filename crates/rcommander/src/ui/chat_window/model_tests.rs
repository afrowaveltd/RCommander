//! The model selector in the chat surface (Phase 43.1).
//!
//! The selector exists because the owner could not tell which provider was about to answer, and had to
//! open a settings page to find out. So the fixtures here drive the rendered chat surface — not the
//! model behind it — and check what a person can actually see and press.

use super::*;
use crate::model::chat_recovery::ModelSelection;
use egui_kittest::{
    Harness,
    kittest::{NodeT, Queryable},
};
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
    let model = routed(dir.path());
    (dir, harness_with(model, language, embedded))
}

/// The selector fixture: two local models, one switched off, one without text capability, and a
/// remote model with a duplicate name on another connection.
fn selector_model(dir: &std::path::Path) -> Model {
    let mut model = routed(dir);
    let catalogue = &mut model.settings.agent.model_catalog;
    catalogue.models[0].model_id = "shared:1b".into();
    catalogue.connections.push(ProviderConnection {
        id: "remote".into(),
        kind: ProviderKind::DeepSeek,
        base_url: "https://api.deepseek.com".into(),
        ..ProviderConnection::default()
    });
    let mut remote = catalogue.models[0].clone();
    remote.id = "remote-model".into();
    remote.connection_id = "remote".into();
    remote.model_id = "shared:1b".into();
    remote.local = false;
    catalogue.models.push(remote);
    let mut remote_off = catalogue.models.last().unwrap().clone();
    remote_off.id = "remote-off".into();
    remote_off.model_id = "remote-off:1b".into();
    remote_off.enabled = false;
    catalogue.models.push(remote_off);
    let mut switched_off = catalogue.models[0].clone();
    switched_off.id = "off-model".into();
    switched_off.model_id = "off:1b".into();
    switched_off.enabled = false;
    catalogue.models.push(switched_off);
    let mut no_text = catalogue.models[1].clone();
    no_text.id = "no-text".into();
    no_text.model_id = "embed:1b".into();
    no_text.capabilities = [Capability::Embeddings].into_iter().collect();
    catalogue.models.push(no_text);
    let route = &mut catalogue.routes[0];
    for id in ["off-model", "no-text", "remote-model", "remote-off"] {
        if !route.model_ids.iter().any(|listed| listed == id) {
            route.model_ids.push(id.into());
        }
    }
    model
}

fn selector_harness(
    language: &str,
    embedded: bool,
) -> (tempfile::TempDir, Harness<'static, (Model, ChatUi)>) {
    let dir = tempfile::tempdir().unwrap();
    let model = selector_model(dir.path());
    (dir, harness_with(model, language, embedded))
}

fn harness_with(
    mut model: Model,
    language: &str,
    embedded: bool,
) -> Harness<'static, (Model, ChatUi)> {
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    model.strings = Box::new(crate::i18n::TranslatorStrings::discover(
        &locale_dir,
        language,
    ));
    Harness::builder()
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
        )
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
    // The detach control lives in the shared surface bar, not in the composer row.
    ui.get_by_label("Detach").click();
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
fn the_selector_lists_four_groups_and_activates_a_switched_off_model() {
    for language in ["en", "cs", "ar"] {
        let (_dir, mut ui) = selector_harness(language, false);
        ui.run();
        let caption = ui.state().0.t("ai.chat.provider");
        ui.get_by_label(&caption).click();
        ui.run();
        for key in [
            "ai.model.group.local",
            "ai.model.group.remote",
            "ai.model.group.local_disabled",
            "ai.model.group.remote_disabled",
        ] {
            let heading = ui.state().0.t(key);
            ui.get_by_label(&heading);
        }
        // The same model name on two connections stays two distinct entries.
        assert_eq!(
            ui.query_all_by_label_contains("shared:1b").count(),
            2,
            "{language}: a duplicate name must not collapse into one entry"
        );
        // A switched-off model is visible and one click enables and selects it.
        ui.query_all_by_label_contains("off:1b")
            .next()
            .expect("the switched-off model is listed")
            .click();
        ui.run();
        let model = &ui.state().0;
        assert!(
            model
                .settings
                .agent
                .model_catalog
                .models
                .iter()
                .find(|entry| entry.id == "off-model")
                .is_some_and(|entry| entry.enabled),
            "{language}: clicking activates the model"
        );
        assert_eq!(
            model.model_selection(),
            ModelSelection::Only("off-model".into()),
            "{language}"
        );
    }
}

#[test]
fn the_selector_refuses_an_unavailable_model_instead_of_implying_repair() {
    let (_dir, mut ui) = selector_harness("en", false);
    ui.run();
    let caption = ui.state().0.t("ai.chat.provider");
    ui.get_by_label(&caption).click();
    ui.run();
    let disabled = {
        let unavailable = ui
            .query_all_by_label_contains("embed:1b")
            .next()
            .expect("the non-text model is listed");
        unavailable.accesskit_node().is_disabled()
    };
    assert!(
        disabled,
        "a model with no text capability is not selectable"
    );
    assert!(
        ui.state_mut()
            .0
            .selectable_models()
            .iter()
            .find(|entry| entry.model == "no-text")
            .is_some_and(|entry| !entry.enabled && !entry.owner_disabled),
        "unavailable is distinct from switched off"
    );
}

#[test]
fn the_selector_can_choose_a_remote_model_explicitly() {
    let (_dir, mut ui) = selector_harness("en", false);
    ui.run();
    let caption = ui.state().0.t("ai.chat.provider");
    ui.get_by_label(&caption).click();
    ui.run();
    ui.query_all_by_label_contains("DeepSeek")
        .next()
        .expect("the remote model is listed")
        .click();
    ui.run();
    let model = &ui.state().0;
    assert_eq!(
        model.model_selection(),
        ModelSelection::Only("remote-model".into())
    );
    assert!(
        model.chat_session.remote_model_selected,
        "choosing a remote model is an explicit remote selection"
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

/// The context question (STAB.1a) is a real panel with real buttons, not a diagnostic string.
///
/// A model that never reported a window pauses the analysis and asks. These tests click the actual
/// sizes in the three languages and prove the choice (or the deferral) reaches the model.
#[test]
fn the_context_question_offers_sizes_and_saves_the_clicked_one() {
    for language in ["en", "cs", "ar"] {
        let dir = tempfile::tempdir().unwrap();
        let mut model = routed(dir.path());
        let binding = rc_core::providers::resolve(&model.effective_catalogue(), "strata-model")
            .map(|resolved| rc_core::generation::GenerationBinding::routed(&resolved))
            .expect("the fixture model");
        model.chat_session.context_choice = Some(crate::model::chat::ContextChoice {
            binding: binding.clone(),
            task: rc_core::generation::GenerationTask::Original,
            fallback: Some(4_096),
            recommendation: Some(65_536),
            architecture: None,
            source_bytes: Some(1_024),
        });
        let mut ui = harness_with(model, language, false);
        ui.run();
        let title = ui.state().0.t("ai.chat.context_choice.title");
        ui.get_by_label(&title);
        // Every prominent size the owner asked for is offered, and the exact count is in the hint.
        for label in ["32K", "64K", "128K", "256K", "512K", "1M"] {
            assert!(
                ui.query_all_by_label(label).next().is_some(),
                "{language}: {label} is offered"
            );
        }
        assert!(
            ui.query_all_by_label("16K").next().is_none(),
            "{language}: a model with no stated ceiling is not offered 16K as the default"
        );
        ui.get_by_label("128K").click();
        ui.run();
        let model = &ui.state().0;
        assert!(
            model.chat_context_choice().is_none(),
            "{language}: the question is answered"
        );
        let saved = model
            .settings
            .agent
            .generation_profiles
            .get(
                &binding,
                Some(rc_core::generation::GenerationTask::Original),
            )
            .and_then(|preferences| preferences.working_context);
        assert_eq!(
            saved,
            std::num::NonZeroU64::new(131_072),
            "{language}: the clicked size is the saved assumption"
        );
    }
}

#[test]
fn the_context_question_can_be_deferred_without_saving_a_window() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = routed(dir.path());
    let binding = rc_core::providers::resolve(&model.effective_catalogue(), "strata-model")
        .map(|resolved| rc_core::generation::GenerationBinding::routed(&resolved))
        .expect("the fixture model");
    model.chat_session.context_choice = Some(crate::model::chat::ContextChoice {
        binding: binding.clone(),
        task: rc_core::generation::GenerationTask::Original,
        fallback: Some(4_096),
        recommendation: None,
        architecture: None,
        source_bytes: None,
    });
    let mut ui = harness_with(model, "en", false);
    ui.run();
    let not_now = ui.state().0.t("ai.chat.context_choice.not_now");
    ui.get_by_label(&not_now).click();
    ui.run();
    let model = &ui.state().0;
    assert!(model.chat_context_choice().is_none(), "the panel is gone");
    assert!(
        model
            .settings
            .agent
            .generation_profiles
            .get(
                &binding,
                Some(rc_core::generation::GenerationTask::Original)
            )
            .is_none(),
        "a deferral is not saved as a window"
    );
}

#[test]
fn a_waiting_handover_is_visible_and_can_be_cancelled_explicitly() {
    let (dir, mut ui) = harness("en", false);
    ui.state_mut().0.chat_session.conversation_id = "ui-wait".into();
    let store = rc_core::handover_queue::HandoverQueueStore::new(dir.path().join("handover-queue"));
    let mut item = rc_core::handover_queue::QueuedHandover::new("ui-wait", "Waiting question", 1);
    item.previous_attempt_verified_clean = true;
    store.enqueue(item).unwrap();
    ui.run();
    let cancel = ui.state().0.t("handover.cancel_action");
    let queued = ui.state().0.t("handover.queued_kept");
    assert!(
        ui.query_all_by_label(&queued).next().is_some(),
        "the kept waiting question is visible"
    );
    ui.get_by_label(&cancel).click();
    ui.run();
    assert!(
        !ui.state().0.has_queued_handover(),
        "the explicit cancel removed it"
    );
}

#[test]
fn an_in_flight_waiting_handover_is_identified_and_only_explicitly_discarded() {
    let (dir, mut ui) = harness("en", false);
    ui.state_mut().0.chat_session.conversation_id = "ui-inflight".into();
    let store = rc_core::handover_queue::HandoverQueueStore::new(dir.path().join("handover-queue"));
    let mut item =
        rc_core::handover_queue::QueuedHandover::new("ui-inflight", "Possibly sent question", 1);
    item.previous_attempt_verified_clean = true;
    item.sending_token = Some("lease-token".into());
    store.enqueue(item).unwrap();
    ui.run();
    let label = ui.state().0.t("handover.in_flight_visible");
    let cancel = ui.state().0.t("handover.cancel_action");
    assert!(
        ui.query_all_by_label(&label).next().is_some(),
        "the in-flight unknown state is visible to the owner"
    );
    assert!(ui.state().0.queued_handover_in_flight());
    ui.get_by_label(&cancel).click();
    ui.run();
    ui.run();
    assert!(!ui.state().0.has_queued_handover());
}
