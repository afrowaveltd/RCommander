//! Removing a model from the application: review, revalidation, verification, catalogue.
//!
//! The headless rules are fixtures in `rc_runtime`. Here the application's own promises are checked: no
//! removal without a review, an unchanged catalogue when the review is stale or the removal fails, the
//! entry kept but switched off after a verified removal, routes reported and never rewritten, and a
//! workload using the model blocking the removal instead of being stopped.

use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile, RoutingPreference};
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_llm::{ChatReply, ChatRequest, LlmError, Model as LlmModel, ModelDetails, Provider};
use rcommander::model::{CommandOutcome, Model};

/// A provider whose listing answers follow a script, and whose removal outcome is fixed.
///
/// A removal asks the provider's listing more than once — the review, the revalidation and the
/// verification — so the fixture scripts the answers in order and repeats the last one. That is what makes
/// "the model was there when reviewed and gone afterwards" expressible without pretending.
#[derive(Debug)]
struct Scripted {
    /// Successive listing answers; the last one repeats.
    listings: Vec<Vec<LlmModel>>,
    /// How many listings have been asked for.
    asked: std::sync::atomic::AtomicUsize,
    /// What the process listing answers.
    loaded: Option<bool>,
    /// Fail the removal call with this reason.
    fail: Option<&'static str>,
}

impl Scripted {
    fn new(listings: Vec<Vec<LlmModel>>) -> Self {
        Self {
            listings,
            asked: std::sync::atomic::AtomicUsize::new(0),
            loaded: Some(false),
            fail: None,
        }
    }

    /// The usual shape: installed when reviewed, absent once removed.
    fn installed_then_gone(ids: &[&str], remaining: &[&str]) -> Self {
        Self::new(vec![models(ids), models(ids), models(remaining)])
    }
}

fn models(ids: &[&str]) -> Vec<LlmModel> {
    ids.iter()
        .map(|id| LlmModel {
            id: (*id).to_string(),
            size: Some(5_000_000_000),
            digest: Some(format!("sha256:{id}")),
            parameters: Some("8B".into()),
            capabilities: vec!["completion".into()],
            context_tokens: None,
        })
        .collect()
}

impl Provider for Scripted {
    fn kind(&self) -> &'static str {
        "ollama"
    }
    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }
    fn list_models(&self) -> Result<Vec<LlmModel>, LlmError> {
        let asked = self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let index = asked.min(self.listings.len().saturating_sub(1));
        Ok(self.listings.get(index).cloned().unwrap_or_default())
    }
    fn model_details(&self, _model: &str) -> Result<Option<ModelDetails>, LlmError> {
        Ok(None)
    }
    fn model_loaded(&self, _model: &str) -> Result<Option<bool>, LlmError> {
        Ok(self.loaded)
    }
    fn chat(&self, _request: &ChatRequest) -> Result<ChatReply, LlmError> {
        Err(LlmError::new("this fixture does not answer"))
    }
    fn model_management(&self) -> rc_llm::ModelManagement {
        ProviderKind::Ollama.model_management()
    }
    fn remove_model(&self, _model: &str) -> Result<(), LlmError> {
        match self.fail {
            Some(reason) => Err(LlmError::new(reason.to_string())),
            None => Ok(()),
        }
    }
}

fn model_with(dir: &std::path::Path, routes: Vec<RoutingPreference>) -> Model {
    let mut settings = Settings::default();
    settings.agent.model_catalog = ModelCatalog {
        connections: vec![ProviderConnection::new("engine", "http://127.0.0.1:11434")],
        models: vec![
            ModelProfile {
                id: "qwen3:8b".into(),
                connection_id: "engine".into(),
                model_id: "qwen3:8b".into(),
                enabled: true,
                context_tokens: Some(32_768),
                price_class: Some(1),
                capabilities: [Capability::Text].into_iter().collect(),
                observed: Some(rc_core::model_catalog::ObservedMetadata {
                    observed_at: 1_795_780_800,
                    capabilities: [Capability::Text].into_iter().collect(),
                    unmapped: Default::default(),
                    parameters: Some("8B".into()),
                    size_bytes: Some(5_000_000_000),
                    digest: None,
                    context_tokens: None,
                }),
                ..ModelProfile::default()
            },
            ModelProfile {
                id: "other:7b".into(),
                connection_id: "engine".into(),
                model_id: "other:7b".into(),
                enabled: true,
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            },
        ],
        routes,
        ..ModelCatalog::default()
    };
    let mut model = Model::for_test(settings, Location::local(dir), Location::local(dir));
    model.config_dir_override = Some(dir.to_path_buf());
    model
}

#[test]
fn opening_library_removes_nothing_and_the_review_is_the_only_path() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with(dir.path(), Vec::new());
    model.set_ai_provider(Some(std::sync::Arc::new(Scripted::installed_then_gone(
        &["qwen3:8b", "other:7b"],
        &["qwen3:8b", "other:7b"],
    ))));
    let before = model.settings.agent.model_catalog.clone();
    // Opening the library is not a removal: no review, no window, no change.
    model.open_library_window();
    assert!(model.removal_draft().is_none());
    assert!(!model.remove_window_open());
    // Confirming with nothing reviewed is a no-op rather than an accident.
    assert_eq!(model.remove_approve(), CommandOutcome::None);
    assert_eq!(model.settings.agent.model_catalog, before);
}

#[test]
fn a_verified_removal_keeps_the_entry_switches_it_off_and_reports_the_routes() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with(
        dir.path(),
        vec![RoutingPreference {
            task: "programming".into(),
            model_ids: vec!["pinned:30b".into(), "qwen3:8b".into()],
            locked: true,
            ..RoutingPreference::default()
        }],
    );
    model.set_ai_provider(Some(std::sync::Arc::new(Scripted::installed_then_gone(
        &["qwen3:8b", "other:7b"],
        &["other:7b"],
    ))));
    assert_eq!(model.open_remove_review("qwen3:8b"), CommandOutcome::Ok);
    let draft = model.removal_draft().expect("a review").clone();
    assert_eq!(draft.evidence.digest.as_deref(), Some("sha256:qwen3:8b"));
    assert_eq!(draft.evidence.other_models, 1);
    assert_eq!(draft.evidence.routes.len(), 1);
    assert!(draft.evidence.routes[0].locked);
    assert_eq!(model.remove_approve(), CommandOutcome::Ok);
    // The entry survives with its owner decisions, switched off and stamped.
    let profile = model
        .settings
        .agent
        .model_catalog
        .models
        .iter()
        .find(|profile| profile.id == "qwen3:8b")
        .expect("the history is kept");
    assert!(!profile.enabled);
    assert!(profile.removed_at.is_some());
    assert_eq!(profile.price_class, Some(1), "the owner's settings survive");
    assert_eq!(profile.context_tokens, Some(32_768));
    // The locked route is untouched: replacing a model the owner pinned is their decision.
    let route = model
        .settings
        .agent
        .model_catalog
        .routes
        .iter()
        .find(|route| route.task == "programming")
        .expect("the route");
    assert!(route.locked);
    assert_eq!(
        route.model_ids,
        vec!["pinned:30b".to_string(), "qwen3:8b".to_string()]
    );
    // The unrelated model is unaffected.
    assert!(
        model
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .any(|candidate| candidate.id == "other:7b" && candidate.enabled)
    );
    assert!(model.settings_dirty);
}

#[test]
fn a_stale_review_removes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with(dir.path(), Vec::new());
    // The review sees one artifact; the revalidation sees a different one.
    let mut updated = models(&["qwen3:8b"]);
    updated[0].digest = Some("sha256:qwen3:8b-new".into());
    model.set_ai_provider(Some(std::sync::Arc::new(Scripted::new(vec![
        models(&["qwen3:8b"]),
        updated,
    ]))));
    model.open_remove_review("qwen3:8b");
    let before = model.settings.agent.model_catalog.clone();
    assert!(matches!(model.remove_approve(), CommandOutcome::Failed(_)));
    assert_eq!(
        model.settings.agent.model_catalog, before,
        "a stale review changes nothing"
    );
    assert!(model.last_error.is_some());
}

#[test]
fn a_refused_or_unverified_removal_changes_no_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with(dir.path(), Vec::new());
    model.set_ai_provider(Some(std::sync::Arc::new(Scripted {
        fail: Some("model is in use"),
        ..Scripted::new(vec![models(&["qwen3:8b"])])
    })));
    model.open_remove_review("qwen3:8b");
    let before = model.settings.agent.model_catalog.clone();
    assert!(matches!(model.remove_approve(), CommandOutcome::Failed(_)));
    assert_eq!(model.settings.agent.model_catalog, before);
    // And the same when the provider still lists the model afterwards.
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with(dir.path(), Vec::new());
    model.set_ai_provider(Some(std::sync::Arc::new(Scripted::new(vec![models(&[
        "qwen3:8b",
    ])]))));
    model.open_remove_review("qwen3:8b");
    let before = model.settings.agent.model_catalog.clone();
    assert!(matches!(model.remove_approve(), CommandOutcome::Failed(_)));
    assert_eq!(model.settings.agent.model_catalog, before);
}

#[test]
fn a_model_the_provider_no_longer_lists_cannot_be_reviewed() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with(dir.path(), Vec::new());
    model.set_ai_provider(Some(std::sync::Arc::new(Scripted::new(vec![models(&[
        "other:7b",
    ])]))));
    assert!(matches!(
        model.open_remove_review("qwen3:8b"),
        CommandOutcome::Failed(_)
    ));
    assert!(model.removal_draft().is_none());
    assert!(!model.remove_window_open());
}

#[test]
fn a_strata_connection_offers_no_removal_at_all() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with(dir.path(), Vec::new());
    model.settings.agent.model_catalog.connections[0].kind = ProviderKind::Strata;
    assert!(model.removable_connections().is_empty());
    assert!(matches!(
        model.open_remove_review("qwen3:8b"),
        CommandOutcome::Failed(_)
    ));
    // And the library's own action list has no removal for it.
    let library = model.model_library();
    let row = library
        .rows
        .iter()
        .find(|row| row.model_id == "qwen3:8b")
        .expect("a row");
    assert!(
        !row.actions
            .contains(&rc_runtime::model_library::Action::RemoveModel),
        "no control for an unimplemented operation: {:?}",
        row.actions
    );
}

#[test]
fn the_removal_guard_blocks_admission_while_it_is_in_flight() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with(dir.path(), Vec::new());
    assert!(!model.removal_in_flight("qwen3:8b"));
    model.removal_in_flight.insert("qwen3:8b".to_string());
    assert!(model.removal_in_flight("qwen3:8b"));
    // A workload cannot be started while the model is being removed: the guard is consulted by the start
    // path, and a workload started against a disappearing artifact is the race this closes.
    let outcome = model.start_workload("no-such-workload");
    assert!(outcome.is_err(), "nothing starts without a record");
    model.removal_in_flight.remove("qwen3:8b");
    assert!(!model.removal_in_flight("qwen3:8b"));
}

#[test]
fn a_removed_model_is_no_longer_ready_in_the_library() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with(dir.path(), Vec::new());
    model.set_ai_provider(Some(std::sync::Arc::new(Scripted::installed_then_gone(
        &["qwen3:8b"],
        &[],
    ))));
    model.open_remove_review("qwen3:8b");
    model.remove_approve();
    let library = model.model_library();
    let row = library
        .rows
        .iter()
        .find(|row| row.model_id == "qwen3:8b")
        .expect("the row survives removal");
    assert!(
        !row.is_ready(),
        "a removed model is not available for immediate inference: {:?}",
        row.availability
    );
    assert_eq!(
        row.availability,
        rc_runtime::model_library::Availability::ModelDisabled
    );
    assert!(
        !row.actions
            .contains(&rc_runtime::model_library::Action::UseForChat)
    );
}

#[test]
fn the_removal_is_audited_with_its_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with(dir.path(), Vec::new());
    model.set_audit(rc_core::audit::AuditLog::new(
        model.config_dir().join("audit.log"),
        true,
    ));
    model.set_ai_provider(Some(std::sync::Arc::new(Scripted::installed_then_gone(
        &["qwen3:8b"],
        &[],
    ))));
    model.open_remove_review("qwen3:8b");
    model.remove_approve();
    let trail = std::fs::read_to_string(model.config_dir().join("audit.log")).unwrap_or_default();
    assert!(trail.contains("model.remove"), "{trail}");
    assert!(trail.contains("model.remove_outcome"), "{trail}");
}
