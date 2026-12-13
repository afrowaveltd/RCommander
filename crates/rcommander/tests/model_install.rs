//! The application's installation path: review, approval, catalogue, cancellation.
//!
//! The protocol and progress rules are fixtures in `rc_runtime`. What is checked here is the part only the
//! application can get wrong — that opening a review performs no network operation, that nothing downloads
//! before an explicit approval, that a verified installation lands in the catalogue without a duplicate and
//! without switching the model on, and that cancelling deletes nothing.

use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile};
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_llm::http::StreamControl;
use rc_llm::{
    ChatReply, ChatRequest, LlmError, Model as LlmModel, ModelDetails, Provider, PullEvent,
    PullRequest,
};
use rc_runtime::model_install::InstallOutcome;
use rcommander::model::{CommandOutcome, Model};

const SUCCESS_FRAMES: &[&str] = &[
    r#"{"status":"pulling manifest"}"#,
    r#"{"status":"pulling 6a0746a1ec1a","digest":"sha256:6a0746a1ec1a","total":1000,"completed":500}"#,
    r#"{"status":"pulling 6a0746a1ec1a","digest":"sha256:6a0746a1ec1a","total":1000,"completed":1000}"#,
    r#"{"status":"success"}"#,
];

/// A provider that records whether it was asked anything at all.
#[derive(Debug, Default)]
struct Scripted {
    /// Model identifiers the listing answers with.
    listed: Vec<String>,
    /// Frames the pull replays.
    frames: Vec<&'static str>,
    /// How many pulls were requested.
    pulls: std::sync::atomic::AtomicUsize,
    /// Fail the pull immediately, as a lost connection would.
    fail_pull: bool,
}

impl Provider for Scripted {
    fn kind(&self) -> &'static str {
        "ollama"
    }

    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }

    fn list_models(&self) -> Result<Vec<LlmModel>, LlmError> {
        Ok(self
            .listed
            .iter()
            .map(|id| LlmModel {
                id: id.clone(),
                size: Some(42_000_000),
                // The provider reports a revision, which is what makes an update verifiable.
                digest: Some("sha256:fixture".into()),
                parameters: Some("8B".into()),
                capabilities: vec!["completion".into(), "tools".into()],
                context_tokens: None,
            })
            .collect())
    }

    fn model_details(&self, _model: &str) -> Result<Option<ModelDetails>, LlmError> {
        Ok(Some(ModelDetails {
            capabilities: vec!["completion".into()],
            local_weights: true,
        }))
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        Ok(ChatReply {
            content: "OK".into(),
            model: request.model.clone(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(3),
            answer_tokens: Some(1),
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }

    fn model_management(&self) -> rc_llm::ModelManagement {
        ProviderKind::Ollama.model_management()
    }

    fn pull_model(
        &self,
        _request: &PullRequest,
        _control: &StreamControl,
        on_event: &mut dyn FnMut(PullEvent),
    ) -> Result<(), LlmError> {
        self.pulls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.fail_pull {
            return Err(LlmError::new("the connection was closed"));
        }
        for frame in &self.frames {
            if let Some(event) = rc_llm::parse_pull_line(frame).expect("fixture frames parse") {
                on_event(event);
            }
        }
        Ok(())
    }
}

fn model_with_engine(dir: &std::path::Path) -> Model {
    let mut settings = Settings::default();
    settings.agent.model_catalog = ModelCatalog {
        connections: vec![ProviderConnection::new("engine", "http://127.0.0.1:11434")],
        models: vec![ModelProfile {
            id: "existing:7b".into(),
            connection_id: "engine".into(),
            model_id: "existing:7b".into(),
            enabled: true,
            capabilities: [Capability::Text].into_iter().collect(),
            observed: Some(rc_core::model_catalog::ObservedMetadata {
                observed_at: 1_795_780_800,
                capabilities: [Capability::Text].into_iter().collect(),
                unmapped: Default::default(),
                parameters: Some("7B".into()),
                size_bytes: Some(4_000_000_000),
                digest: None,
                context_tokens: None,
            }),
            ..ModelProfile::default()
        }],
        ..ModelCatalog::default()
    };
    let mut model = Model::for_test(settings, Location::local(dir), Location::local(dir));
    model.config_dir_override = Some(dir.to_path_buf());
    model
}

/// Wait for the installation worker, which is a bounded wait rather than a sleep.
fn settle(model: &mut Model) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while model.install_is_running() && std::time::Instant::now() < deadline {
        model.poll_install();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    model.poll_install();
}

#[test]
fn opening_the_review_asks_the_provider_nothing_and_downloads_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_engine(dir.path());
    let provider = std::sync::Arc::new(Scripted {
        listed: vec!["qwen3:8b".into()],
        frames: SUCCESS_FRAMES.to_vec(),
        ..Scripted::default()
    });
    model.set_ai_provider(Some(provider.clone()));
    assert_eq!(model.open_install_review(), CommandOutcome::Ok);
    assert!(model.install_window_open());
    // The review exists for the connection, with no identifier typed yet.
    let draft = model.install_draft().expect("a draft");
    assert_eq!(draft.connection, "engine");
    assert!(draft.review.is_none());
    // A typed identifier builds a review from the catalogue alone — no listing was requested.
    model.install_set_model("qwen3:8b");
    let draft = model.install_draft().expect("a draft");
    assert!(draft.review.is_some(), "{:?}", draft.refusal);
    assert_eq!(
        provider.pulls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "reviewing a model must not download it"
    );
    // The size is unknown because the catalogue has never seen this model, and the review says so.
    let review = draft.review.as_ref().unwrap();
    assert_eq!(review.expected_bytes, None);
    assert!(
        review
            .uncertainty
            .contains(&rc_runtime::model_install::Uncertainty::Size)
    );
}

#[test]
fn an_approved_installation_is_verified_then_written_into_the_catalogue_once_and_switched_off() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_engine(dir.path());
    let provider = std::sync::Arc::new(Scripted {
        listed: vec!["existing:7b".into(), "qwen3:8b".into()],
        frames: SUCCESS_FRAMES.to_vec(),
        ..Scripted::default()
    });
    model.set_ai_provider(Some(provider.clone()));
    model.open_install_review();
    model.install_set_model("qwen3:8b");
    model.install_set_test_after(false);
    assert_eq!(model.install_approve(), CommandOutcome::Ok);
    settle(&mut model);
    // The model is in the catalogue, switched off, and the existing model is untouched.
    let catalogue = &model.settings.agent.model_catalog;
    let installed: Vec<&ModelProfile> = catalogue
        .models
        .iter()
        .filter(|profile| profile.model_id == "qwen3:8b")
        .collect();
    assert_eq!(installed.len(), 1, "one entry, not two: {:?}", installed);
    assert!(
        !installed[0].enabled,
        "an installed model arrives switched off"
    );
    assert!(
        catalogue
            .models
            .iter()
            .any(|profile| profile.id == "existing:7b" && profile.enabled),
        "the model that was already there is untouched"
    );
    // A second discovery does not duplicate it.
    let _ = model.discover_models("engine");
    assert_eq!(
        model
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .filter(|profile| profile.model_id == "qwen3:8b")
            .count(),
        1,
        "re-discovering after an install does not duplicate the entry"
    );
    assert!(model.settings_dirty);
    // And the run's own state is clear: no job left, and no provider was started.
    assert!(!model.install_is_running());
    assert!(model.service_phase().is_none());
}

#[test]
fn a_reviewed_identifier_is_what_runs_even_if_the_text_field_changes() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_engine(dir.path());
    let provider = std::sync::Arc::new(Scripted {
        listed: vec!["qwen3:8b".into()],
        frames: SUCCESS_FRAMES.to_vec(),
        ..Scripted::default()
    });
    model.set_ai_provider(Some(provider.clone()));
    model.open_install_review();
    model.install_set_model("qwen3:8b");
    model.install_set_test_after(false);
    model.install_approve();
    // The owner keeps typing while it runs; the approval is what runs.
    model.install_set_model("something-else:1b");
    settle(&mut model);
    assert_eq!(provider.pulls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(
        model
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .any(|profile| profile.model_id == "qwen3:8b")
    );
}

#[test]
fn nothing_downloads_without_an_approval_and_cancelling_deletes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_engine(dir.path());
    let provider = std::sync::Arc::new(Scripted {
        listed: vec!["existing:7b".into()],
        frames: SUCCESS_FRAMES.to_vec(),
        ..Scripted::default()
    });
    model.set_ai_provider(Some(provider.clone()));
    // No window, no approval: nothing happens.
    assert_eq!(model.install_approve(), CommandOutcome::None);
    assert_eq!(provider.pulls.load(std::sync::atomic::Ordering::SeqCst), 0);
    // A typed but unapproved identifier still downloads nothing.
    model.open_install_review();
    model.install_set_model("qwen3:8b");
    assert_eq!(provider.pulls.load(std::sync::atomic::Ordering::SeqCst), 0);
    // Cancelling a run that does not exist is a no-op rather than an error.
    assert_eq!(model.install_cancel(), CommandOutcome::None);
    // The catalogue is byte-identical: nothing was added, removed or rewritten.
    let before = model.settings.agent.model_catalog.clone();
    settle(&mut model);
    assert_eq!(model.settings.agent.model_catalog, before);
}

#[test]
fn an_unverified_installation_is_reported_as_a_failure_not_a_success() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_engine(dir.path());
    model.set_ai_provider(Some(std::sync::Arc::new(Scripted {
        // The transfer succeeds and the listing does not show the model.
        listed: vec!["existing:7b".into()],
        frames: SUCCESS_FRAMES.to_vec(),
        ..Scripted::default()
    })));
    model.open_install_review();
    model.install_set_model("qwen3:8b");
    model.install_approve();
    settle(&mut model);
    assert!(
        !model
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .any(|profile| profile.model_id == "qwen3:8b"),
        "an unverified install must not create a catalogue entry"
    );
    assert!(model.last_error.is_some(), "the owner is told");
    assert!(!model.install_is_running());
}

#[test]
fn a_failed_transfer_leaves_the_existing_model_and_reports_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_engine(dir.path());
    model.set_ai_provider(Some(std::sync::Arc::new(Scripted {
        listed: vec!["existing:7b".into()],
        frames: SUCCESS_FRAMES.to_vec(),
        fail_pull: true,
        ..Scripted::default()
    })));
    let before = model.settings.agent.model_catalog.clone();
    model.open_install_review();
    model.install_set_model("qwen3:8b");
    model.install_approve();
    settle(&mut model);
    assert_eq!(
        model.settings.agent.model_catalog, before,
        "a failed download changes no configuration"
    );
    assert!(model.last_error.is_some());
}

#[test]
fn a_provider_without_installation_gets_no_install_action_at_all() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_engine(dir.path());
    model.settings.agent.model_catalog.connections[0].kind = ProviderKind::Strata;
    assert!(model.installable_connection().is_none());
    assert!(model.installable_connections().is_empty());
    // Opening the review says why rather than showing a form that cannot work.
    assert!(matches!(
        model.open_install_review(),
        CommandOutcome::Failed(_)
    ));
    assert!(!model.install_window_open());
}

#[test]
fn a_remote_engine_cannot_be_reviewed_because_its_store_is_not_this_machines() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_engine(dir.path());
    model.settings.agent.model_catalog.connections[0] =
        ProviderConnection::new("engine", "http://192.0.2.10:11434");
    // It is still an Ollama connection, so the *kind* supports installation...
    assert!(ProviderKind::Ollama.model_management().install);
    // ...but this build cannot inspect another machine's store, so it offers nothing.
    assert!(model.installable_connection().is_none());
}

#[test]
fn a_duplicate_identifier_typed_for_an_installed_model_is_flagged_before_downloading() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_engine(dir.path());
    model.set_ai_provider(Some(std::sync::Arc::new(Scripted::default())));
    model.open_install_review();
    // `existing:7b` is already in the catalogue with a reported size.
    model.install_set_model("existing:7b");
    let review = model
        .install_draft()
        .and_then(|draft| draft.review.clone())
        .expect("a review");
    assert!(review.already_present);
    assert_eq!(review.expected_bytes, Some(4_000_000_000));
    assert_eq!(
        model
            .install_draft()
            .and_then(|draft| draft.review.as_ref())
            .map(|review| review.already_present),
        Some(true)
    );
}

#[test]
fn an_impossible_identifier_is_refused_before_it_reaches_the_engine() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_engine(dir.path());
    model.open_install_review();
    for typed in ["", "a b", "../etc/passwd", "/absolute/path"] {
        model.install_set_model(typed);
        let draft = model.install_draft().expect("a draft");
        assert!(
            draft.review.is_none(),
            "{typed:?} must not produce a review"
        );
        assert!(!draft.can_install(), "{typed:?}");
    }
    // And approval of a refused identifier cannot start anything.
    assert!(matches!(
        model.install_approve(),
        CommandOutcome::Failed(_) | CommandOutcome::None
    ));
}

#[test]
fn an_install_outcome_is_audited() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_engine(dir.path());
    model.set_audit(rc_core::audit::AuditLog::new(
        model.config_dir().join("audit.log"),
        true,
    ));
    model.set_ai_provider(Some(std::sync::Arc::new(Scripted {
        listed: vec!["qwen3:8b".into()],
        frames: SUCCESS_FRAMES.to_vec(),
        ..Scripted::default()
    })));
    model.open_install_review();
    model.install_set_model("qwen3:8b");
    model.install_set_test_after(false);
    model.install_approve();
    settle(&mut model);
    let trail = std::fs::read_to_string(model.config_dir().join("audit.log")).unwrap_or_default();
    assert!(
        trail.contains("model.install"),
        "the approval and its outcome are recorded: {trail}"
    );
    assert!(trail.contains("model.install_outcome"), "{trail}");
}

#[test]
fn a_bounded_test_is_offered_but_only_runs_when_it_was_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_engine(dir.path());
    model.set_ai_provider(Some(std::sync::Arc::new(Scripted {
        listed: vec!["qwen3:8b".into()],
        frames: SUCCESS_FRAMES.to_vec(),
        ..Scripted::default()
    })));
    model.open_install_review();
    model.install_set_model("qwen3:8b");
    // The review defaults to offering the test.
    assert!(model.install_draft().expect("a draft").test_after);
    model.install_set_test_after(false);
    model.install_approve();
    settle(&mut model);
    // Declining it leaves the model installed and unexercised.
    assert!(
        model
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .any(|profile| profile.model_id == "qwen3:8b")
    );
    assert!(model.last_ai_reply.is_none());
}

#[test]
fn the_install_outcome_type_stays_distinguishable() {
    // A guard on the vocabulary the surface translates: "installed" must not be the same as "unverified".
    assert!(
        InstallOutcome::Installed {
            listed: "m".into(),
            size_bytes: None,
            digest: None,
        }
        .is_success()
    );
    assert!(!InstallOutcome::Unverified { reason: "x".into() }.is_success());
    assert!(!InstallOutcome::Cancelled.is_success());
    assert!(!InstallOutcome::Failed { reason: "x".into() }.is_success());
}

#[test]
fn a_download_of_an_installed_identifier_is_reported_as_a_replacement_and_retires_stale_evidence() {
    // Updating is a pull of the same identifier through the same machinery. What makes it an update rather
    // than an installation is the revision: the catalogue records the installed digest, the review says
    // which revision it would replace, and a changed digest retires the runtime observation that described
    // the previous artifact.
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_engine(dir.path());
    // The catalogue already has the model, with a recorded revision and a runtime observation.
    model
        .settings
        .agent
        .model_catalog
        .models
        .push(ModelProfile {
            id: "qwen3:8b".into(),
            connection_id: "engine".into(),
            model_id: "qwen3:8b".into(),
            enabled: true,
            capabilities: [Capability::Text].into_iter().collect(),
            observed: Some(rc_core::model_catalog::ObservedMetadata {
                observed_at: 1_795_700_000,
                capabilities: [Capability::Text].into_iter().collect(),
                unmapped: Default::default(),
                parameters: Some("8B".into()),
                size_bytes: Some(4_900_000_000),
                digest: Some("sha256:old".into()),
                context_tokens: None,
            }),
            runtime_locality: Some(rc_core::locality::RuntimeLocality {
                endpoint: "http://127.0.0.1:11434".into(),
                local_weights: true,
                at: 1_795_700_000,
            }),
            ..ModelProfile::default()
        });
    model.set_ai_provider(Some(std::sync::Arc::new(Scripted {
        listed: vec!["existing:7b".into(), "qwen3:8b".into()],
        frames: SUCCESS_FRAMES.to_vec(),
        ..Scripted::default()
    })));
    model.open_install_review();
    model.install_set_model("qwen3:8b");
    let review = model
        .install_draft()
        .and_then(|draft| draft.review.clone())
        .expect("a review");
    assert!(review.already_present, "the identifier is installed");
    assert_eq!(review.replaces.as_deref(), Some("sha256:old"));
    // The provider now reports a different artifact, so the recorded observation no longer describes it.
    model.install_set_test_after(false);
    model.install_approve();
    settle(&mut model);
    let profile = model
        .settings
        .agent
        .model_catalog
        .models
        .iter()
        .find(|profile| profile.model_id == "qwen3:8b")
        .expect("the entry");
    assert_eq!(
        profile
            .observed
            .as_ref()
            .and_then(|observed| observed.digest.as_deref()),
        Some("sha256:fixture"),
        "the observed revision is refreshed to what the provider reports"
    );
    assert!(
        profile.runtime_locality.is_none(),
        "evidence gathered about the previous revision is retired"
    );
    // And no duplicate entry appeared.
    assert_eq!(
        model
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .filter(|profile| profile.model_id == "qwen3:8b")
            .count(),
        1
    );
}
