use super::*;

#[test]
fn chat_composer_asks_before_using_the_remembered_remote_model() {
    use crate::Side;
    use crate::model::chat_recovery::ModelSelection;
    use crate::{theme::Palette, ui::chat_window};
    use egui_kittest::{
        Harness,
        kittest::{By, Queryable},
    };

    for (language, embedded, checkbox) in [
        ("en", false, "Use a remote model"),
        ("cs", true, "Použít vzdálený model"),
        ("ar", true, "استخدام نموذج بعيد"),
    ] {
        let reported_model = (language != "ar").then_some("upstream/DeepSeek-Revision");
        let wire = ReviewedWire::start_for_model(
            std::time::Duration::ZERO,
            reported_model.unwrap_or_default(),
        );
        let (mut model, local_calls, _profile) = routed_model(true, 100_000);
        let catalogue = &mut model.settings.agent.model_catalog;
        catalogue
            .connections
            .push(rc_core::providers::ProviderConnection::new(
                "remote-fixture",
                &wire.url,
            ));
        let mut remote = catalogue.models[0].clone();
        remote.id = "remote-model".into();
        remote.model_id = "tiny:cloud".into();
        remote.connection_id = "remote-fixture".into();
        catalogue.models.push(remote);
        catalogue.routes[0]
            .model_ids
            .insert(0, "remote-model".into());
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        model.strings = Box::new(crate::i18n::TranslatorStrings::discover(
            &locale_dir,
            language,
        ));
        model.settings.agent.profile = "user".into();
        model.refresh_policy();
        assert_eq!(
            model.set_model_selection(ModelSelection::Only("tiny".into())),
            CommandOutcome::Ok
        );

        let mut ui = Harness::builder().allow_missing_glyphs().build_ui_state(
            move |ui, (model, view)| {
                if embedded {
                    chat_window::pane(ui, model, view, &Palette::light(), Side::Right);
                } else {
                    chat_window::show(ui.ctx(), model, view, &Palette::light(), ui.max_rect());
                }
            },
            (model, chat_window::ChatUi::default()),
        );
        let send = ui.state().0.t("ai.chat.send");
        let yes = ui.state().0.t("dialog.yes");
        let no = ui.state().0.t("dialog.no");
        ui.state_mut().0.chat().input = "PRIVATE FIRST QUESTION".into();
        ui.run();
        ui.get_by_label(&send).click();
        ui.step();
        settle(&mut ui.state_mut().0);
        assert_eq!(wire.count(), 0);

        ui.get_by_label(checkbox).click();
        ui.run();
        assert_eq!(
            ui.state_mut()
                .0
                .set_model_selection(ModelSelection::Only("remote-model".into())),
            CommandOutcome::Ok
        );
        ui.state_mut().0.chat().input = "ONLY THIS REMOTE QUESTION".into();
        ui.run();
        ui.get_by_label(&send).click();
        ui.run();
        assert_eq!(wire.count(), 0);
        assert!(
            ui.state()
                .0
                .chat_remote_review()
                .unwrap()
                .contains(&wire.url)
        );
        ui.get_by_label(&no).click();
        ui.run();
        assert_eq!(wire.count(), 0);
        assert_eq!(ui.state_mut().0.chat().input, "ONLY THIS REMOTE QUESTION");
        let selected = ModelSelection::Only("remote-model".into());
        assert_eq!(ui.state().0.model_selection(), selected);
        let draft = By::new().role(egui::accesskit::Role::MultilineTextInput);
        ui.root().get(draft.clone()).focus();
        ui.step();
        ui.key_down(egui::Key::Enter);
        ui.step();
        assert!(ui.state().0.chat_remote_review().is_some(), "{language}");
        ui.run();
        let before_remote = booked(&ui.state().0);
        ui.get_by_label(&yes).click();
        ui.step();
        settle(&mut ui.state_mut().0);
        assert_eq!(ui.state().0.model_selection(), selected);
        assert_eq!(ui.state().0.chat_session.answering_model(), reported_model);
        ui.run();
        if reported_model.is_none() {
            ui.get_by_label(&ui.state().0.t("ai.chat.answering_unknown"));
            let requested = ui.state().0.chat_session.requested_binding_label().unwrap();
            assert!(requested.contains("tiny:cloud"));
            ui.get_by_label(
                &ui.state()
                    .0
                    .tf("ai.chat.requested_model", &[("model", &requested)]),
            );
        }
        let bodies = wire.bodies();
        assert_eq!(bodies.len(), 1);
        assert_eq!(booked(&ui.state().0), before_remote - 65);
        assert!(bodies[0].contains("ONLY THIS REMOTE QUESTION"));
        assert!(bodies[0].contains("tiny:cloud"));
        assert!(!bodies[0].contains("PRIVATE FIRST QUESTION"));
        assert_eq!(
            ui.state_mut()
                .0
                .chat()
                .last_receipt
                .as_ref()
                .unwrap()
                .connection_id,
            "remote-fixture"
        );

        ui.state_mut().0.chat().input = "SECOND REMOTE QUESTION NEEDS REVIEW".into();
        ui.run();
        ui.get_by_label(&send).click();
        ui.run();
        assert!(
            ui.state()
                .0
                .chat_remote_review()
                .unwrap()
                .contains(&wire.url)
        );
        assert_eq!(wire.count(), 1);
        ui.get_by_label(&no).click();
        ui.run();
        assert_eq!(ui.state().0.model_selection(), selected);
        ui.get_by_label(checkbox).click();
        ui.state_mut().0.chat().input = "PRIVATE THIRD QUESTION".into();
        ui.run();
        ui.get_by_label(&send).click();
        ui.step();
        settle(&mut ui.state_mut().0);
        assert_eq!(local_calls.lock().unwrap().len(), 2);
        assert_eq!(wire.count(), 1);

        let profile = ui.state().0.config_dir();
        let settings_path = profile.join("settings.toml");
        let mut writer = crate::settings_writer::SettingsWriter::new(&settings_path);
        assert!(ui.state().0.settings_dirty);
        assert!(matches!(
            writer.force_save(&ui.state().0.settings, Instant::now()),
            crate::settings_writer::SaveOutcome::Saved
        ));
        let mut settings = Settings::load(&settings_path).unwrap();
        settings.agent.allow_remote_models = true;
        let mut restarted = Model::for_test(
            settings,
            Location::local(&profile),
            Location::local(&profile),
        );
        restarted.config_dir_override = Some(profile);
        restarted.refresh_policy();
        restarted.ai_backend = ui.state().0.ai_backend.clone();
        assert!(!restarted.chat().remote_model_selected);
        restarted.chat().input = "LOCAL AFTER RESTART".into();
        assert_eq!(restarted.chat_send(), CommandOutcome::Ok);
        settle(&mut restarted);
        assert_eq!(local_calls.lock().unwrap().len(), 3);
        assert_eq!(wire.count(), 1);
        restarted.chat().remote_model_selected = true;
        restarted.chat().input = "REMOTE WITH EXISTING PERMISSION".into();
        assert_eq!(restarted.chat_send(), CommandOutcome::Ok);
        assert!(restarted.chat_remote_review().is_none());
        settle(&mut restarted);
        assert_eq!(wire.count(), 2);
        assert!(wire.bodies()[1].contains("REMOTE WITH EXISTING PERMISSION"));
        assert!(!wire.bodies()[1].contains("LOCAL AFTER RESTART"));
    }
}

#[test]
fn local_failure_and_revoked_permission_never_dial_the_remote_binding() {
    use rc_core::policy::{Grant, Operation, Policy};
    let remote = ReviewedWire::start(std::time::Duration::ZERO);
    let (mut model, calls, _profile) = routed_model(true, 100_000);
    let catalogue = &mut model.settings.agent.model_catalog;
    catalogue.models[0].enabled = false;
    catalogue
        .connections
        .push(rc_core::providers::ProviderConnection::new(
            "remote-fixture",
            &remote.url,
        ));
    let mut entry = catalogue.models[0].clone();
    entry.id = "remote".into();
    entry.connection_id = "remote-fixture".into();
    entry.model_id = "tiny:cloud".into();
    entry.enabled = true;
    catalogue.models.push(entry);
    catalogue.routes[0].model_ids.push("remote".into());
    model.settings.agent.allow_remote_models = true;
    model.chat().input = "Protected question".into();
    assert!(matches!(model.chat_send(), CommandOutcome::Failed(_)));
    assert!(model.chat_remote_review().is_none());
    assert_eq!(remote.count(), 0);
    assert!(calls.lock().unwrap().is_empty());

    let mut policy = Policy::restrictive();
    policy.grant(Grant::new("network", "Network access", &[Operation::Network]).any_root());
    assert!(policy.revoke("network"));
    model.egress_broker().update_policy(&policy);
    model.chat().remote_model_selected = true;
    assert!(matches!(model.chat_send(), CommandOutcome::Failed(_)));
    assert!(model.chat_remote_review().is_none());
    assert!(model.egress_broker().grants().is_empty());
    assert_eq!(model.chat().input, "Protected question");
    assert_eq!(remote.count(), 0);
}

#[test]
fn an_unreachable_local_engine_holds_the_task_for_recovery_without_using_remote() {
    struct StoppedEngine;
    impl rc_runtime::Backend for StoppedEngine {
        fn chat(
            &self,
            _: &rc_core::providers::ResolvedModel,
            _: &ChatRequest,
        ) -> Result<ChatReply, LlmError> {
            panic!("an unverified local model must never see the prompt");
        }

        fn verify_local_weights(
            &self,
            _: &rc_core::providers::ResolvedModel,
        ) -> Result<bool, LlmError> {
            Err(LlmError {
                transport: Some(rc_llm::http::HttpErrorKind::Connection),
                ..LlmError::new("fixture local connection refused")
            })
        }
    }

    let remote = ReviewedWire::start(std::time::Duration::ZERO);
    let (mut model, _, _profile) = routed_model(true, 100_000);
    let catalogue = &mut model.settings.agent.model_catalog;
    catalogue
        .connections
        .push(rc_core::providers::ProviderConnection::new(
            "remote-fixture",
            &remote.url,
        ));
    let mut entry = catalogue.models[0].clone();
    entry.id = "remote".into();
    entry.connection_id = "remote-fixture".into();
    entry.model_id = "tiny:cloud".into();
    catalogue.models.push(entry);
    catalogue.routes[0].model_ids.push("remote".into());
    model.settings.agent.allow_remote_models = true;
    model.ai_backend = Some(Arc::new(StoppedEngine));
    model.chat().input = "Keep this task on the device".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);
    let recovery = model
        .chat_recovery()
        .expect("the stopped engine can be reviewed and started");
    assert_eq!(recovery.request.input, "Keep this task on the device");
    assert!(recovery.request.local_only);
    assert_eq!(recovery.current.model, "tiny");
    assert!(model.chat_remote_review().is_none());
    assert_eq!(booked(&model), 100_000);
    assert_eq!(remote.count(), 0);
    model.chat_stop();
}

#[test]
fn service_recovery_uses_the_frozen_binding_when_the_next_choice_changes() {
    use crate::model::{
        chat_recovery::{ChatRecovery, ModelSelection, RecoveryStage},
        local_service::PendingRestart,
    };
    let (mut model, calls, _profile) = routed_model(true, 100_000);
    let catalogue = &mut model.settings.agent.model_catalog;
    let mut second = catalogue.models[0].clone();
    second.id = "next-model".into();
    second.model_id = "next:2b".into();
    catalogue.models.push(second);

    let attempt = model.attempt_for("tiny").unwrap();
    let mut request = PendingRestart::new("default", "The frozen question");
    request.local_only = true;
    request.selection = ModelSelection::Only("tiny".into());
    request.binding.clone_from(&attempt.binding);
    model.chat_recovery = Some(ChatRecovery {
        request,
        preferred: attempt.clone(),
        current: attempt,
        stage: RecoveryStage::Starting,
        evidence: None,
        steps: Vec::new(),
        alternatives: Vec::new(),
        resumed_once: false,
    });
    assert_eq!(
        model.set_model_selection(ModelSelection::Only("next-model".into())),
        CommandOutcome::Ok
    );
    model.chat().input = "The next draft".into();

    let original = model.settings.agent.model_catalog.connections[0]
        .base_url
        .clone();
    model.settings.agent.model_catalog.connections[0].base_url = "http://127.0.0.1:18435".into();
    assert!(matches!(
        model.recovery_service_ready("default"),
        CommandOutcome::Failed(_)
    ));
    assert!(calls.lock().unwrap().is_empty());
    model.settings.agent.model_catalog.connections[0].base_url = original;
    assert_eq!(model.recovery_service_ready("default"), CommandOutcome::Ok);
    settle(&mut model);
    assert_eq!(model.chat().last_receipt.as_ref().unwrap().model_id, "tiny");
    assert_eq!(model.chat().input, "The next draft");
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].contains("The frozen question"));
    assert!(!calls[0].contains("The next draft"));
}

#[test]
fn handover_policy_selects_the_next_authorized_local_route() {
    use crate::model::{
        chat_recovery::{
            AttemptOutcome, ChatRecovery, ModelSelection, RecoveryStage, RecoveryStep,
        },
        local_service::PendingRestart,
    };
    let (mut model, calls, _profile) = routed_model(true, 100_000);
    let catalogue = &mut model.settings.agent.model_catalog;
    let mut backup = catalogue.models[0].clone();
    backup.id = "backup".into();
    backup.model_id = "backup:1b".into();
    backup.connection_id = "default".into();
    backup.context_tokens = Some(8_192);
    backup.max_output_tokens = Some(256);
    catalogue.models.push(backup);
    catalogue.routes[0].model_ids.push("backup".into());

    let tiny = model.attempt_for("tiny").unwrap();
    let mut request = PendingRestart::new("default", "Frozen question");
    request.selection = ModelSelection::Automatic;
    request.binding.clone_from(&tiny.binding);
    request.tried = vec!["tiny".into()];
    request.prompt_tokens = 100;
    request.max_output_tokens = 256;
    model.chat_recovery = Some(ChatRecovery {
        request,
        preferred: tiny.clone(),
        current: tiny.clone(),
        stage: RecoveryStage::Planning,
        evidence: None,
        steps: vec![RecoveryStep {
            attempt: tiny,
            outcome: AttemptOutcome::Failed,
        }],
        alternatives: Vec::new(),
        resumed_once: false,
    });

    let outcome = model.recovery_declined();
    assert!(matches!(outcome, CommandOutcome::Ok));
    let recovery = model.chat_recovery().expect("the recovery is still active");
    assert_eq!(
        recovery.current.model, "backup",
        "the handover policy picked the next authorized local route"
    );
    assert_ne!(recovery.stage, RecoveryStage::Unavailable);
    assert_eq!(recovery.request.input, "Frozen question");
    assert!(calls.lock().unwrap().is_empty(), "no replay was sent yet");
    model.chat_stop();
}

#[test]
fn handover_policy_keeps_a_strict_choice_and_reports_when_no_route_waits() {
    use crate::model::{
        chat_recovery::{
            AttemptOutcome, ChatRecovery, ModelSelection, RecoveryStage, RecoveryStep,
        },
        local_service::PendingRestart,
    };
    let (mut model, _calls, _profile) = routed_model(true, 100_000);
    let tiny = model.attempt_for("tiny").unwrap();
    let mut request = PendingRestart::new("default", "Frozen question");
    request.selection = ModelSelection::Automatic;
    request.binding.clone_from(&tiny.binding);
    request.tried = vec!["tiny".into()];
    request.prompt_tokens = 100;
    request.max_output_tokens = 256;
    model.chat_recovery = Some(ChatRecovery {
        request,
        preferred: tiny.clone(),
        current: tiny.clone(),
        stage: RecoveryStage::Planning,
        evidence: None,
        steps: vec![RecoveryStep {
            attempt: tiny.clone(),
            outcome: AttemptOutcome::Failed,
        }],
        alternatives: Vec::new(),
        resumed_once: false,
    });
    let expected = model.t("handover.wait.unavailable");
    let _ = model.recovery_declined();
    let recovery = model
        .chat_recovery()
        .expect("the recovery stays for inspection");
    assert_eq!(recovery.stage, RecoveryStage::Unavailable);
    assert_eq!(recovery.evidence.as_deref(), Some(expected.as_str()));

    let mut request = recovery.request.clone();
    request.selection = ModelSelection::Only("tiny".into());
    model.chat_recovery = Some(ChatRecovery {
        request,
        preferred: tiny.clone(),
        current: tiny.clone(),
        stage: RecoveryStage::Planning,
        evidence: None,
        steps: vec![RecoveryStep {
            attempt: tiny.clone(),
            outcome: AttemptOutcome::Failed,
        }],
        alternatives: Vec::new(),
        resumed_once: false,
    });
    let _ = model.recovery_declined();
    let recovery = model.chat_recovery().unwrap();
    assert_eq!(recovery.stage, RecoveryStage::Unavailable);
    assert_eq!(recovery.current.model, "tiny");
}

#[test]
fn a_stored_destination_grant_allows_remote_handover_until_revoked() {
    use crate::model::{
        chat_recovery::{
            AttemptOutcome, ChatRecovery, ModelSelection, RecoveryStage, RecoveryStep,
        },
        local_service::PendingRestart,
    };
    use rc_core::handover::RouteKey;
    let (mut model, _calls, _profile) = routed_model(true, 100_000);
    model.settings.agent.allow_remote_models = true;
    {
        let catalogue = &mut model.settings.agent.model_catalog;
        let mut remote = catalogue.models[0].clone();
        remote.id = "remote".into();
        remote.model_id = "remote:1b".into();
        remote.connection_id = "default".into();
        remote.local = false;
        remote.locality_override = Some(rc_core::locality::OwnerLocality::Remote);
        remote.context_tokens = Some(8_192);
        remote.max_output_tokens = Some(256);
        remote.prices = rc_core::model_catalog::TokenPrices {
            input: Some(1_000_000),
            cached_input: None,
            output: Some(1_000_000),
        };
        catalogue.models.push(remote);
        catalogue.routes[0].model_ids.push("remote".into());
    }
    let tiny = model.attempt_for("tiny").unwrap();
    let make_recovery = |model: &mut Model| {
        let mut request = PendingRestart::new("default", "Frozen remote question");
        request.selection = ModelSelection::Automatic;
        request.binding.clone_from(&tiny.binding);
        request.tried = vec!["tiny".into()];
        request.prompt_tokens = 100;
        request.max_output_tokens = 256;
        model.chat_recovery = Some(ChatRecovery {
            request,
            preferred: tiny.clone(),
            current: tiny.clone(),
            stage: RecoveryStage::Planning,
            evidence: None,
            steps: vec![RecoveryStep {
                attempt: tiny.clone(),
                outcome: AttemptOutcome::Failed,
            }],
            alternatives: Vec::new(),
            resumed_once: false,
        });
    };

    // No grant: the remote destination is explicitly unauthorized and waits.
    make_recovery(&mut model);
    let expected_unauthorized = model.t("handover.wait.unauthorized");
    let _ = model.recovery_declined();
    let recovery = model.chat_recovery().unwrap();
    assert_eq!(recovery.stage, RecoveryStage::Unavailable);
    assert_eq!(
        recovery.evidence.as_deref(),
        Some(expected_unauthorized.as_str())
    );
    assert_eq!(recovery.current.model, "tiny");

    // One stored grant is enough; no second approval is requested.
    model
        .grant_handover(
            RouteKey::new("default", "remote"),
            "http://127.0.0.1:11434",
            "default",
        )
        .unwrap();
    assert!(
        model
            .handover_grant(
                &RouteKey::new("default", "remote"),
                "http://127.0.0.1:11434",
                "default"
            )
            .is_some()
    );
    make_recovery(&mut model);
    let expected_continue = model.tf(
        "handover.continuing",
        &[
            ("provider", "Ollama"),
            ("model", "remote"),
            ("previous", "Ollama"),
        ],
    );
    let _ = model.recovery_declined();
    let recovery = model.chat_recovery().unwrap();
    assert_eq!(recovery.current.model, "remote");
    assert_eq!(
        recovery.evidence.as_deref(),
        Some(expected_continue.as_str())
    );

    // Revocation takes effect immediately for the next handover decision.
    assert!(model.revoke_handover(
        &RouteKey::new("default", "remote"),
        "http://127.0.0.1:11434",
        "default"
    ));
    make_recovery(&mut model);
    let _ = model.recovery_declined();
    let recovery = model.chat_recovery().unwrap();
    assert_eq!(recovery.stage, RecoveryStage::Unavailable);
    let revoked_expected = model.t("handover.wait.revoked");
    assert_eq!(
        recovery.evidence.as_deref(),
        Some(revoked_expected.as_str())
    );
    model.chat_stop();
}

#[test]
fn a_queued_handover_is_independent_of_the_composer_and_resumes_once() {
    use crate::model::{
        chat_recovery::{
            AttemptOutcome, ChatRecovery, ModelSelection, RecoveryStage, RecoveryStep,
        },
        local_service::PendingRestart,
    };
    use rc_core::handover_queue::HandoverQueueStore;
    let (mut model, calls, _dir) = routed_model(true, 100_000);
    let tiny = model.attempt_for("tiny").unwrap();
    let mut request = PendingRestart::new("default", "Frozen queued question");
    request.selection = ModelSelection::Automatic;
    request.binding.clone_from(&tiny.binding);
    request.tried = vec!["tiny".into()];
    request.prompt_tokens = 100;
    request.max_output_tokens = 256;
    model.chat_recovery = Some(ChatRecovery {
        request,
        preferred: tiny.clone(),
        current: tiny.clone(),
        stage: RecoveryStage::Planning,
        evidence: None,
        steps: vec![RecoveryStep {
            attempt: tiny,
            outcome: AttemptOutcome::Failed,
        }],
        alternatives: Vec::new(),
        resumed_once: false,
    });
    let _ = model.recovery_declined();
    let queued = model.queued_handovers();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].input, "Frozen queued question");
    assert!(queued[0].previous_attempt_verified_clean);
    assert_eq!(queued[0].wait_reason, "handover.wait.unavailable");

    // Another client holding the lease must not start it.
    let store = HandoverQueueStore::new(model.config_dir().join("handover-queue"));
    let conversation = model.chat_session.conversation_id.clone();
    let lease = store
        .acquire(
            &conversation,
            "other-client",
            chrono::Local::now().timestamp(),
            300,
        )
        .unwrap();
    model.chat_recovery = None;
    model.chat_session.input = "A newer unfinished draft".into();
    assert_eq!(model.resume_queued_handover(), CommandOutcome::None);
    assert!(calls.lock().unwrap().is_empty());
    drop(lease);

    // Make a second authorized local route available, then let the restart resume once.
    {
        let catalogue = &mut model.settings.agent.model_catalog;
        let mut backup = catalogue.models[0].clone();
        backup.id = "backup".into();
        backup.model_id = "backup:1b".into();
        backup.connection_id = "default".into();
        backup.context_tokens = Some(8_192);
        backup.max_output_tokens = Some(256);
        catalogue.models.push(backup);
        catalogue.routes[0].model_ids.push("backup".into());
    }
    assert!(matches!(model.resume_queued_handover(), CommandOutcome::Ok));
    settle(&mut model);
    let sent = calls.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "the queued question was sent once");
    assert!(sent[0].contains("Frozen queued question"));
    assert!(!sent[0].contains("A newer unfinished draft"));
    assert!(model.queued_handovers().is_empty());
    assert_eq!(
        model.resume_queued_handover(),
        CommandOutcome::None,
        "a second client finds nothing to start"
    );
}

#[test]
fn a_mid_stream_partial_answer_continues_on_another_route_without_replaying_tools() {
    use std::sync::Mutex;
    struct PartialThenContinue {
        calls: Arc<Mutex<Vec<(String, String)>>>,
    }
    impl rc_runtime::Backend for PartialThenContinue {
        fn has_local_weights(&self, _: &rc_core::providers::ResolvedModel) -> bool {
            true
        }
        fn chat(
            &self,
            resolved: &rc_core::providers::ResolvedModel,
            request: &ChatRequest,
        ) -> Result<ChatReply, LlmError> {
            let prompt = request
                .messages
                .iter()
                .map(|message| message.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            self.calls
                .lock()
                .unwrap()
                .push((resolved.provider_model.clone(), prompt));
            if resolved.provider_model == "tiny:1b" {
                return Err(LlmError::new("stream disconnected"));
            }
            Ok(ChatReply {
                content: "continued safely".into(),
                model: request.model.clone(),
                done_reason: Some("stop".into()),
                prompt_tokens: Some(100),
                answer_tokens: Some(10),
                tool_calls: Vec::new(),
                reasoning: None,
            })
        }
        fn chat_stream(
            &self,
            resolved: &rc_core::providers::ResolvedModel,
            request: &ChatRequest,
            _: &rc_llm::StreamControl,
            on_event: &mut dyn FnMut(rc_llm::StreamEvent<'_>),
        ) -> Result<ChatReply, LlmError> {
            if resolved.provider_model == "tiny:1b" {
                let prompt = request
                    .messages
                    .iter()
                    .map(|message| message.content.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                self.calls
                    .lock()
                    .unwrap()
                    .push((resolved.provider_model.clone(), prompt));
                on_event(rc_llm::StreamEvent::Activity);
                on_event(rc_llm::StreamEvent::Text("Partial answer "));
                return Err(LlmError::new("stream disconnected"));
            }
            self.chat(resolved, request)
        }
    }
    let (mut model, _calls, _dir) = routed_model(true, 100_000);
    {
        let catalogue = &mut model.settings.agent.model_catalog;
        let mut backup = catalogue.models[0].clone();
        backup.id = "backup".into();
        backup.model_id = "backup:1b".into();
        backup.connection_id = "default".into();
        backup.context_tokens = Some(8_192);
        backup.max_output_tokens = Some(256);
        catalogue.models.push(backup);
        catalogue.routes[0].model_ids.push("backup".into());
    }
    let seen = Arc::new(Mutex::new(Vec::new()));
    model.ai_backend = Some(Arc::new(PartialThenContinue {
        calls: seen.clone(),
    }));
    model.chat().input = "Original question".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);
    if model.chat_recovery().is_some() {
        let _ = model.recovery_service_ready("default");
        settle(&mut model);
    }
    let calls = seen.lock().unwrap().clone();
    assert_eq!(
        calls
            .iter()
            .map(|(model, _)| model.as_str())
            .collect::<Vec<_>>(),
        ["tiny:1b", "backup:1b"],
        "the failed route is not retried and the continuation runs once"
    );
    assert!(calls[1].1.contains("Partial answer "));
    assert!(
        calls[1].1.contains("Original question"),
        "the continuation context still contains the original question"
    );
    assert!(
        !calls[1].1.contains("stream disconnected"),
        "the failure message is not fed back as context"
    );
    assert!(
        calls[1].1.to_lowercase().contains("correct it explicitly"),
        "the continuing model may correct a wrong conclusion: {}",
        calls[1].1
    );
    let lines: Vec<_> = model
        .chat_session
        .lines
        .iter()
        .filter(|line| line.speaker == Speaker::Model)
        .map(|line| line.text.clone())
        .collect();
    assert!(lines.iter().any(|text| text.contains("Partial answer")));
    assert!(lines.iter().any(|text| text.contains("continued safely")));
}

#[test]
fn a_continuation_wait_is_queued_but_never_auto_resumed() {
    use crate::model::{
        chat_recovery::{
            AttemptOutcome, ChatRecovery, ModelSelection, RecoveryStage, RecoveryStep,
        },
        local_service::PendingRestart,
    };
    let (mut model, calls, _dir) = routed_model(true, 100_000);
    let tiny = model.attempt_for("tiny").unwrap();
    let mut request = PendingRestart::new("default", "Continue the interrupted answer");
    request.selection = ModelSelection::Automatic;
    request.binding.clone_from(&tiny.binding);
    request.tried = vec!["tiny".into()];
    request.continuation = true;
    request.prompt_tokens = 100;
    request.max_output_tokens = 256;
    model.chat_recovery = Some(ChatRecovery {
        request,
        preferred: tiny.clone(),
        current: tiny.clone(),
        stage: RecoveryStage::Planning,
        evidence: None,
        steps: vec![RecoveryStep {
            attempt: tiny,
            outcome: AttemptOutcome::Failed,
        }],
        alternatives: Vec::new(),
        resumed_once: false,
    });
    let _ = model.recovery_declined();
    let queued = model.queued_handovers();
    assert_eq!(queued.len(), 1);
    assert!(!queued[0].previous_attempt_verified_clean);
    model.chat_recovery = None;
    assert_eq!(model.resume_queued_handover(), CommandOutcome::None);
    assert!(calls.lock().unwrap().is_empty());
}

#[test]
fn revoking_the_grant_while_waiting_keeps_the_item_and_rechecks_on_resume() {
    use crate::model::{
        chat_recovery::{
            AttemptOutcome, ChatRecovery, ModelSelection, RecoveryStage, RecoveryStep,
        },
        local_service::PendingRestart,
    };
    use rc_core::handover::RouteKey;
    let (mut model, calls, _dir) = routed_model(true, 100_000);
    model.settings.agent.allow_remote_models = true;
    {
        let catalogue = &mut model.settings.agent.model_catalog;
        let mut remote = catalogue.models[0].clone();
        remote.id = "remote".into();
        remote.model_id = "remote:1b".into();
        remote.connection_id = "default".into();
        remote.local = false;
        remote.locality_override = Some(rc_core::locality::OwnerLocality::Remote);
        remote.context_tokens = Some(8_192);
        remote.max_output_tokens = Some(256);
        remote.prices = rc_core::model_catalog::TokenPrices {
            input: Some(1_000_000),
            cached_input: None,
            output: Some(1_000_000),
        };
        catalogue.models.push(remote);
        catalogue.routes[0].model_ids.push("remote".into());
    }
    let tiny = model.attempt_for("tiny").unwrap();
    let mut request = PendingRestart::new("default", "Frozen waiting question");
    request.selection = ModelSelection::Automatic;
    request.binding.clone_from(&tiny.binding);
    request.tried = vec!["tiny".into()];
    request.prompt_tokens = 100;
    request.max_output_tokens = 256;
    model.chat_recovery = Some(ChatRecovery {
        request,
        preferred: tiny.clone(),
        current: tiny.clone(),
        stage: RecoveryStage::Planning,
        evidence: None,
        steps: vec![RecoveryStep {
            attempt: tiny,
            outcome: AttemptOutcome::Failed,
        }],
        alternatives: Vec::new(),
        resumed_once: false,
    });
    let _ = model.recovery_declined();
    let queued = model.queued_handovers();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].wait_reason, "handover.wait.unauthorized");

    // Grant then revoke while the item waits: resume rechecks and keeps it waiting.
    let route = RouteKey::new("default", "remote");
    model
        .grant_handover(route.clone(), "http://127.0.0.1:11434", "default")
        .unwrap();
    assert!(model.revoke_handover(&route, "http://127.0.0.1:11434", "default"));
    model.chat_recovery = None;
    assert_eq!(model.resume_queued_handover(), CommandOutcome::None);
    assert!(calls.lock().unwrap().is_empty());
    let queued = model.queued_handovers();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].wait_reason, "handover.wait.revoked");
    assert!(model.has_queued_handover());
}

#[test]
fn a_new_question_keeps_waiting_work_and_cancellation_is_explicit() {
    use crate::model::{
        chat_recovery::{
            AttemptOutcome, ChatRecovery, ModelSelection, RecoveryStage, RecoveryStep,
        },
        local_service::PendingRestart,
    };
    let (mut model, _calls, _dir) = routed_model(true, 100_000);
    let tiny = model.attempt_for("tiny").unwrap();
    let mut request = PendingRestart::new("default", "Waiting question");
    request.selection = ModelSelection::Automatic;
    request.binding.clone_from(&tiny.binding);
    request.tried = vec!["tiny".into()];
    request.prompt_tokens = 100;
    request.max_output_tokens = 256;
    model.chat_recovery = Some(ChatRecovery {
        request,
        preferred: tiny.clone(),
        current: tiny.clone(),
        stage: RecoveryStage::Planning,
        evidence: None,
        steps: vec![RecoveryStep {
            attempt: tiny,
            outcome: AttemptOutcome::Failed,
        }],
        alternatives: Vec::new(),
        resumed_once: false,
    });
    let _ = model.recovery_declined();
    assert!(model.has_queued_handover());
    model.chat_session.input = "A newer question".into();
    let _ = model.chat_send_from(None);
    assert!(
        model.has_queued_handover(),
        "a new question must not silently delete waiting work"
    );
    assert_eq!(model.cancel_queued_handover(), CommandOutcome::Ok);
    assert!(!model.has_queued_handover());
    assert_eq!(model.cancel_queued_handover(), CommandOutcome::None);
    model.chat_stop();
}

#[test]
fn restored_provider_availability_rechecks_and_resumes_the_queue_once() {
    use crate::model::{
        chat_recovery::{
            AttemptOutcome, ChatRecovery, ModelSelection, RecoveryStage, RecoveryStep,
        },
        local_service::PendingRestart,
    };
    let (mut model, calls, _dir) = routed_model(true, 100_000);
    let tiny = model.attempt_for("tiny").unwrap();
    let mut request = PendingRestart::new("default", "Queued for later availability");
    request.selection = ModelSelection::Automatic;
    request.binding.clone_from(&tiny.binding);
    request.tried = vec!["tiny".into()];
    request.prompt_tokens = 100;
    request.max_output_tokens = 256;
    model.chat_recovery = Some(ChatRecovery {
        request,
        preferred: tiny.clone(),
        current: tiny.clone(),
        stage: RecoveryStage::Planning,
        evidence: None,
        steps: vec![RecoveryStep {
            attempt: tiny,
            outcome: AttemptOutcome::Failed,
        }],
        alternatives: Vec::new(),
        resumed_once: false,
    });
    let _ = model.recovery_declined();
    assert!(model.has_queued_handover());
    model.chat_recovery = None;
    {
        let catalogue = &mut model.settings.agent.model_catalog;
        let mut backup = catalogue.models[0].clone();
        backup.id = "backup".into();
        backup.model_id = "backup:1b".into();
        backup.connection_id = "default".into();
        backup.context_tokens = Some(8_192);
        backup.max_output_tokens = Some(256);
        catalogue.models.push(backup);
        catalogue.routes[0].model_ids.push("backup".into());
    }
    // The provider-ready callback with no active recovery re-evaluates waiting work.
    assert!(matches!(
        model.recovery_service_ready("default"),
        CommandOutcome::Ok
    ));
    settle(&mut model);
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert!(!model.has_queued_handover());
    assert_eq!(model.resume_queued_handover(), CommandOutcome::None);
}

#[test]
fn an_unknown_write_outcome_waits_and_is_never_auto_resumed() {
    use crate::model::{
        chat_recovery::{
            AttemptOutcome, ChatRecovery, ModelSelection, RecoveryStage, RecoveryStep,
        },
        local_service::PendingRestart,
    };
    let (mut model, calls, _dir) = routed_model(true, 100_000);
    let tiny = model.attempt_for("tiny").unwrap();
    let mut request = PendingRestart::new("default", "Question after unknown write");
    request.selection = ModelSelection::Automatic;
    request.binding.clone_from(&tiny.binding);
    request.tried = vec!["tiny".into()];
    request.write_unknown = true;
    request.prompt_tokens = 100;
    request.max_output_tokens = 256;
    model.chat_recovery = Some(ChatRecovery {
        request,
        preferred: tiny.clone(),
        current: tiny.clone(),
        stage: RecoveryStage::Planning,
        evidence: None,
        steps: vec![RecoveryStep {
            attempt: tiny,
            outcome: AttemptOutcome::Failed,
        }],
        alternatives: Vec::new(),
        resumed_once: false,
    });
    let _ = model.recovery_declined();
    let expected = model.t("handover.wait.unknown_write");
    let recovery = model.chat_recovery().unwrap();
    assert_eq!(recovery.stage, RecoveryStage::Unavailable);
    assert_eq!(recovery.evidence.as_deref(), Some(expected.as_str()));
    let queued = model.queued_handovers();
    assert_eq!(queued.len(), 1);
    assert!(queued[0].write_unknown);
    assert!(!queued[0].previous_attempt_verified_clean);
    model.chat_recovery = None;
    assert_eq!(model.resume_queued_handover(), CommandOutcome::None);
    assert!(calls.lock().unwrap().is_empty());
}

#[test]
fn a_failure_before_output_hands_over_once_without_a_duplicate_question() {
    struct FailBeforeOutput {
        calls: Arc<std::sync::Mutex<Vec<String>>>,
    }
    impl rc_runtime::Backend for FailBeforeOutput {
        fn has_local_weights(&self, _: &rc_core::providers::ResolvedModel) -> bool {
            true
        }
        fn chat(
            &self,
            resolved: &rc_core::providers::ResolvedModel,
            request: &ChatRequest,
        ) -> Result<ChatReply, LlmError> {
            self.calls
                .lock()
                .unwrap()
                .push(resolved.provider_model.clone());
            if resolved.provider_model == "tiny:1b" {
                return Err(LlmError::new("injected before-output failure"));
            }
            Ok(ChatReply {
                content: "backup answer".into(),
                model: request.model.clone(),
                done_reason: Some("stop".into()),
                prompt_tokens: Some(50),
                answer_tokens: Some(5),
                tool_calls: Vec::new(),
                reasoning: None,
            })
        }
    }
    let (mut model, _calls, _dir) = routed_model(true, 100_000);
    {
        let catalogue = &mut model.settings.agent.model_catalog;
        let mut backup = catalogue.models[0].clone();
        backup.id = "backup".into();
        backup.model_id = "backup:1b".into();
        backup.connection_id = "default".into();
        backup.context_tokens = Some(8_192);
        backup.max_output_tokens = Some(256);
        catalogue.models.push(backup);
        catalogue.routes[0].model_ids.push("backup".into());
    }
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    model.ai_backend = Some(Arc::new(FailBeforeOutput {
        calls: seen.clone(),
    }));
    model.chat().input = "Only one question".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);
    if model.chat_recovery().is_some() {
        let _ = model.recovery_service_ready("default");
        settle(&mut model);
    }
    assert_eq!(seen.lock().unwrap().as_slice(), ["tiny:1b", "backup:1b"]);
    let questions = model
        .chat_session
        .lines
        .iter()
        .filter(|line| line.speaker == Speaker::User && line.text.contains("Only one question"))
        .count();
    assert_eq!(
        questions, 1,
        "the withdrawn placeholder is retried exactly once"
    );
    assert!(
        model
            .chat_session
            .lines
            .iter()
            .any(|line| line.text.contains("backup answer"))
    );
}

#[test]
fn two_actual_model_clients_race_for_one_queued_handover() {
    use crate::model::{
        chat_recovery::{
            AttemptOutcome, ChatRecovery, ModelSelection, RecoveryStage, RecoveryStep,
        },
        local_service::PendingRestart,
    };
    let (mut first, calls_first, dir) = routed_model(true, 100_000);
    let tiny = first.attempt_for("tiny").unwrap();
    let mut request = PendingRestart::new("default", "Race waiting question");
    request.selection = ModelSelection::Automatic;
    request.binding.clone_from(&tiny.binding);
    request.tried = vec!["tiny".into()];
    request.prompt_tokens = 100;
    request.max_output_tokens = 256;
    first.chat_recovery = Some(ChatRecovery {
        request,
        preferred: tiny.clone(),
        current: tiny.clone(),
        stage: RecoveryStage::Planning,
        evidence: None,
        steps: vec![RecoveryStep {
            attempt: tiny,
            outcome: AttemptOutcome::Failed,
        }],
        alternatives: Vec::new(),
        resumed_once: false,
    });
    let _ = first.recovery_declined();
    assert_eq!(first.queued_handovers().len(), 1);
    let conversation = first.chat_session.conversation_id.clone();
    first.chat_recovery = None;
    let (mut second, calls_second, _other_dir) = routed_model(true, 100_000);
    second.config_dir_override = Some(dir.path().to_path_buf());
    second.chat_session.conversation_id = conversation.clone();
    {
        let catalogue = &mut first.settings.agent.model_catalog;
        let mut backup = catalogue.models[0].clone();
        backup.id = "backup".into();
        backup.model_id = "backup:1b".into();
        backup.connection_id = "default".into();
        backup.context_tokens = Some(8_192);
        backup.max_output_tokens = Some(256);
        catalogue.models.push(backup);
        catalogue.routes[0].model_ids.push("backup".into());
        second.settings.agent.model_catalog = catalogue.clone();
    }
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let barrier_a = barrier.clone();
    let barrier_b = barrier;
    let handle_a = std::thread::spawn(move || {
        barrier_a.wait();
        let outcome = first.resume_queued_handover();
        (first, outcome)
    });
    let handle_b = std::thread::spawn(move || {
        barrier_b.wait();
        let outcome = second.resume_queued_handover();
        (second, outcome)
    });
    let (mut first, outcome_a) = handle_a.join().unwrap();
    let (mut second, outcome_b) = handle_b.join().unwrap();
    settle(&mut first);
    settle(&mut second);
    let started = [&outcome_a, &outcome_b]
        .iter()
        .filter(|outcome| matches!(outcome, CommandOutcome::Ok))
        .count();
    assert_eq!(
        started, 1,
        "exactly one client starts the work: {outcome_a:?} {outcome_b:?}"
    );
    assert_eq!(
        calls_first.lock().unwrap().len() + calls_second.lock().unwrap().len(),
        1,
        "the provider is called once across both clients"
    );
    let store = rc_core::handover_queue::HandoverQueueStore::new(dir.path().join("handover-queue"));
    assert!(
        store.get(&conversation).unwrap().is_none(),
        "the winner removed the queue item"
    );
}

#[test]
fn handover_keeps_frozen_czech_identity_reasoning_tools_and_rejects_unknown_window() {
    use crate::model::{
        chat_recovery::{
            AttemptOutcome, ChatRecovery, ModelSelection, RecoveryStage, RecoveryStep,
        },
        local_service::PendingRestart,
    };
    let (mut model, _calls, _profile) = routed_model(true, 100_000);
    model.settings.language = "cs".into();
    let catalogue = &mut model.settings.agent.model_catalog;
    for profile in &mut catalogue.models {
        profile
            .capabilities
            .insert(rc_core::model_catalog::Capability::ToolCalling);
        profile
            .capabilities
            .insert(rc_core::model_catalog::Capability::Reasoning);
    }
    let mut backup = catalogue.models[0].clone();
    backup.id = "backup".into();
    backup.model_id = "backup:1b".into();
    backup.connection_id = "default".into();
    backup.context_tokens = Some(8_192);
    backup.max_output_tokens = Some(256);
    catalogue.models.push(backup);
    catalogue.routes[0].model_ids.push("backup".into());

    let tiny = model.attempt_for("tiny").unwrap();
    let mut request = PendingRestart::new("default", "Opravte částku na 1 250 Kč");
    request.selection = ModelSelection::Automatic;
    request.binding.clone_from(&tiny.binding);
    request.tried = vec!["tiny".into()];
    request.prompt_tokens = 100;
    request.max_output_tokens = 256;
    request.participant = "cz-project".into();
    request.turn_id = 4;
    request.language = "cs".into();
    request.reasoning = true;
    request.required_tools = vec!["files.write".into()];
    model.chat_recovery = Some(ChatRecovery {
        request: request.clone(),
        preferred: tiny.clone(),
        current: tiny.clone(),
        stage: RecoveryStage::Planning,
        evidence: None,
        steps: vec![RecoveryStep {
            attempt: tiny.clone(),
            outcome: AttemptOutcome::Failed,
        }],
        alternatives: Vec::new(),
        resumed_once: false,
    });
    assert!(matches!(model.recovery_declined(), CommandOutcome::Ok));
    let recovery = model.chat_recovery().expect("recovery remains active");
    assert_eq!(recovery.current.model, "backup");
    assert_eq!(recovery.request.participant, "cz-project");
    assert_eq!(recovery.request.turn_id, 4);
    assert_eq!(recovery.request.language, "cs");
    assert!(recovery.request.reasoning);
    assert_eq!(recovery.request.required_tools, vec!["files.write"]);
    model.chat_stop();

    // An unknown destination window must not be treated as unlimited: it cannot be selected.
    let backup_profile = model
        .settings
        .agent
        .model_catalog
        .models
        .iter_mut()
        .find(|model| model.id == "backup")
        .unwrap();
    backup_profile.context_tokens = None;
    backup_profile.provider_context_tokens = None;
    backup_profile.observed = None;
    let tiny = model.attempt_for("tiny").unwrap();
    model.chat_recovery = Some(ChatRecovery {
        request,
        preferred: tiny.clone(),
        current: tiny.clone(),
        stage: RecoveryStage::Planning,
        evidence: None,
        steps: vec![RecoveryStep {
            attempt: tiny,
            outcome: AttemptOutcome::Failed,
        }],
        alternatives: Vec::new(),
        resumed_once: false,
    });
    let _ = model.recovery_declined();
    let recovery = model.chat_recovery().expect("unknown window keeps waiting");
    assert_eq!(
        recovery.current.model, "tiny",
        "unknown window is not unlimited"
    );
    assert_eq!(recovery.stage, RecoveryStage::Unavailable);
    model.chat_stop();
}

#[test]
fn a_czech_turn_with_reasoning_and_offered_tools_freezes_real_handover_requirements() {
    use rc_core::generation::{GenerationPreferences, ReasoningSetting};
    let (mut model, _calls, _profile) = routed_model(true, 100_000);
    model.settings.language = "cs".into();
    model.chat_session.conversation_id = "cz-project".into();
    let binding = model.chat_generation_bindings().remove(0);
    model.settings.agent.generation_profiles.set(
        binding,
        None,
        GenerationPreferences {
            reasoning: Some(ReasoningSetting::On),
            ..GenerationPreferences::default()
        },
    );
    let catalogue = &mut model.settings.agent.model_catalog;
    let tiny = &mut catalogue.models[0];
    tiny.capabilities
        .insert(rc_core::model_catalog::Capability::ToolCalling);
    tiny.capabilities
        .insert(rc_core::model_catalog::Capability::Reasoning);
    model.chat().input = "Opravte částku na 1 250 Kč".into();
    assert!(matches!(model.chat_send_from(None), CommandOutcome::Ok));
    let attempt = model.attempt_for("tiny").unwrap();
    let job = model
        .chat_session
        .job
        .as_ref()
        .expect("the admitted turn has a running job");
    assert!(
        job.reasoning,
        "the requested reasoning preference is recorded"
    );
    assert!(
        !job.required_tools.is_empty(),
        "the offered tool catalogue is recorded"
    );
    let frozen = model.frozen_turn(&attempt, job);
    assert_eq!(frozen.participant, "cz-project");
    assert!(frozen.turn_id >= 1);
    assert_eq!(frozen.language, "cs");
    assert!(frozen.reasoning);
    assert!(
        frozen.required_tools.is_empty(),
        "a clean turn requires no tool"
    );
    assert_ne!(frozen.participant, "chat");
    model.chat_stop();
}

#[test]
fn terminal_recovery_notice_is_not_sticky_but_active_recovery_is_kept() {
    use crate::model::{
        chat_recovery::{
            AttemptOutcome, ChatRecovery, ModelSelection, RecoveryStage, RecoveryStep,
        },
        local_service::PendingRestart,
    };
    let (mut model, _calls, _profile) = routed_model(true, 100_000);
    let tiny = model.attempt_for("tiny").unwrap();
    let mut request = PendingRestart::new("default", "Frozen question");
    request.selection = ModelSelection::Automatic;
    request.binding.clone_from(&tiny.binding);
    let exhausted = ChatRecovery {
        request,
        preferred: tiny.clone(),
        current: tiny.clone(),
        stage: RecoveryStage::Unavailable,
        evidence: Some("nothing answered".into()),
        steps: vec![RecoveryStep {
            attempt: tiny.clone(),
            outcome: AttemptOutcome::Failed,
        }],
        alternatives: Vec::new(),
        resumed_once: false,
    };
    model.chat_recovery = Some(exhausted);
    assert!(model.chat_recovery().is_some());
    model.chat_recovery = Some(ChatRecovery {
        stage: RecoveryStage::Planning,
        ..model.chat_recovery.take().unwrap()
    });
    model.clear_terminal_chat_recovery();
    assert!(
        model.chat_recovery().is_some(),
        "an active recovery is never discarded by the stale-notice cleanup"
    );
    model.chat_recovery.as_mut().unwrap().stage = RecoveryStage::Unavailable;
    model.clear_terminal_chat_recovery();
    assert!(model.chat_recovery().is_none());
    // Starting a fresh question also clears a previously exhausted notice.
    let tiny = model.attempt_for("tiny").unwrap();
    let mut request = PendingRestart::new("default", "Frozen question");
    request.selection = ModelSelection::Automatic;
    request.binding.clone_from(&tiny.binding);
    model.chat_recovery = Some(ChatRecovery {
        request,
        preferred: tiny.clone(),
        current: tiny,
        stage: RecoveryStage::Unavailable,
        evidence: None,
        steps: Vec::new(),
        alternatives: Vec::new(),
        resumed_once: false,
    });
    model.chat().input = "Fresh question".into();
    let _ = model.chat_send_from(None);
    assert!(
        model.chat_recovery().is_none(),
        "a new owner question clears the stale unavailable banner"
    );
    model.chat_stop();
}
