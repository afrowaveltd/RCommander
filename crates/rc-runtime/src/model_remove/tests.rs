//! The removal contract, against the cases the assignment names.
//!
//! Offline throughout: a scripted provider answers the listing, the process listing and the removal, so
//! every rule — evidence, revalidation, verification, unknown outcomes — is exercised without touching a
//! model store. The owner's installed models are never removed by a fixture.

use super::*;
use rc_core::model_catalog::RoutingPreference;
use rc_core::providers::ProviderKind;
use rc_llm::{ChatReply, ChatRequest, LlmError, Model, ModelDetails, ModelManagement};

/// A provider whose listing, loaded state and removal behaviour are scripted.
#[derive(Debug)]
struct Scripted {
    /// What the listing answers with.
    listed: Vec<Model>,
    /// What the process listing answers, `None` for "did not say".
    loaded: Option<bool>,
    /// What the listing answers *after* a removal attempt.
    after: Vec<Model>,
    /// Fail the removal call itself.
    fail_removal: Option<&'static str>,
    /// Fail the listing after the removal, as a lost connection would.
    fail_listing_after: bool,
}

impl Scripted {
    fn new(ids: &[&str]) -> Self {
        Self {
            listed: models(ids),
            loaded: Some(false),
            after: Vec::new(),
            fail_removal: None,
            fail_listing_after: false,
        }
    }
}

fn models(ids: &[&str]) -> Vec<Model> {
    ids.iter()
        .map(|id| Model {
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

    fn list_models(&self) -> Result<Vec<Model>, LlmError> {
        Ok(self.listed.clone())
    }

    fn model_details(&self, _model: &str) -> Result<Option<ModelDetails>, LlmError> {
        Ok(None)
    }

    fn chat(&self, _request: &ChatRequest) -> Result<ChatReply, LlmError> {
        Err(LlmError::new("this fixture does not answer"))
    }

    fn model_management(&self) -> ModelManagement {
        ProviderKind::Ollama.model_management()
    }

    fn remove_model(&self, _model: &str) -> Result<(), LlmError> {
        match self.fail_removal {
            Some(reason) => Err(LlmError::new(reason.to_string())),
            None => Ok(()),
        }
    }
}

/// The removal call succeeded and the listing afterwards is the scripted one.
#[derive(Debug)]
struct Removed(Scripted);

impl Provider for Removed {
    fn kind(&self) -> &'static str {
        "ollama"
    }
    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }
    fn list_models(&self) -> Result<Vec<Model>, LlmError> {
        if self.0.fail_listing_after {
            return Err(LlmError::new("the connection was closed"));
        }
        Ok(self.0.after.clone())
    }
    fn model_details(&self, _model: &str) -> Result<Option<ModelDetails>, LlmError> {
        Ok(None)
    }
    fn chat(&self, _request: &ChatRequest) -> Result<ChatReply, LlmError> {
        Err(LlmError::new("this fixture does not answer"))
    }
    fn model_management(&self) -> ModelManagement {
        ProviderKind::Ollama.model_management()
    }
    fn remove_model(&self, _model: &str) -> Result<(), LlmError> {
        Ok(())
    }
}

/// The process listing the fixtures answer with: this model is loaded in memory.
fn loaded_state() -> Option<bool> {
    let scripted = Scripted {
        loaded: Some(true),
        ..Scripted::new(&["qwen3:8b"])
    };
    scripted.loaded
}

fn connection() -> rc_core::providers::ProviderConnection {
    rc_core::providers::ProviderConnection::new("engine", "http://127.0.0.1:11434")
}

fn known() -> Known {
    Known {
        routes: vec![RouteUse {
            task: "chat".into(),
            locked: false,
            position: 0,
            primary: true,
        }],
        selected_for_chat: true,
        workloads: Vec::new(),
        other_models: 2,
    }
}

#[test]
fn the_evidence_says_what_was_found_and_what_cannot_be_known() {
    let evidence = gather(
        &connection(),
        "qwen3:8b",
        Ok(models(&["other:7b", "qwen3:8b"])),
        loaded_state(),
        known(),
    )
    .expect("evidence");
    assert_eq!(evidence.listed.as_deref(), Some("qwen3:8b"));
    assert_eq!(evidence.digest.as_deref(), Some("sha256:qwen3:8b"));
    assert_eq!(evidence.reported_bytes, Some(5_000_000_000));
    assert_eq!(evidence.loaded, Some(true), "loaded is reported as a fact");
    assert_eq!(evidence.other_models, 2);
    assert_eq!(evidence.routes.len(), 1);
    assert!(evidence.routes[0].primary);
    assert!(evidence.selected_for_chat);
    // The three facts a client cannot establish are stated rather than guessed.
    assert!(
        evidence
            .unknown
            .contains(&RemovalUncertainty::ReclaimableSpace)
    );
    assert!(evidence.unknown.contains(&RemovalUncertainty::ExternalUse));
    assert!(
        evidence
            .unknown
            .contains(&RemovalUncertainty::StoreLocation)
    );
    // A model that is loaded is still removable: loaded is not the same as busy. The review says so.
    assert_eq!(evidence.loaded, Some(true));
}

#[test]
fn a_model_the_provider_does_not_list_cannot_be_removed() {
    let refusal = gather(
        &connection(),
        "absent:1b",
        Ok(models(&["other:7b"])),
        Some(false),
        Known::default(),
    )
    .expect_err("not installed");
    assert!(matches!(refusal, RemovalRefusal::NotInstalled { .. }));
    // A listing that could not be read is not evidence of absence: it is a refusal with a reason.
    let refusal = gather(
        &connection(),
        "qwen3:8b",
        Err(LlmError::new("the server did not answer")),
        None,
        Known::default(),
    )
    .expect_err("no listing");
    assert!(matches!(refusal, RemovalRefusal::ListingUnavailable { .. }));
}

#[test]
fn a_running_workload_blocks_removal_and_nothing_is_deleted() {
    let reviewed = gather(
        &connection(),
        "qwen3:8b",
        Ok(models(&["qwen3:8b"])),
        Some(false),
        known(),
    )
    .expect("evidence");
    let refusal = plan(
        &reviewed,
        &connection(),
        Ok(models(&["qwen3:8b"])),
        &["workload-7".to_string()],
    )
    .expect_err("a workload is using it");
    match refusal {
        RemovalRefusal::WorkloadRunning { workloads } => {
            assert_eq!(workloads, vec!["workload-7".to_string()])
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_review_of_a_different_artifact_is_stale_and_refused() {
    // The owner reviewed qwen3:8b with one digest; by the time they press the button the model has been
    // replaced by a newer artifact. Deleting it would destroy something they never reviewed.
    let reviewed = gather(
        &connection(),
        "qwen3:8b",
        Ok(models(&["qwen3:8b"])),
        Some(false),
        known(),
    )
    .expect("evidence");
    let mut updated = models(&["qwen3:8b"]);
    updated[0].digest = Some("sha256:qwen3:8b-new".into());
    let refusal = plan(&reviewed, &connection(), Ok(updated), &[]).expect_err("stale");
    assert!(matches!(refusal, RemovalRefusal::StaleReview { .. }));
    // The connection itself changing is stale too.
    let other = rc_core::providers::ProviderConnection::new("elsewhere", "http://127.0.0.1:11434");
    assert!(matches!(
        plan(&reviewed, &other, Ok(models(&["qwen3:8b"])), &[]),
        Err(RemovalRefusal::StaleReview { .. })
    ));
    // And an unchanged world revalidates cleanly.
    assert!(plan(&reviewed, &connection(), Ok(models(&["qwen3:8b"])), &[]).is_ok());
}

#[test]
fn a_verified_removal_is_reported_only_when_the_listing_agrees() {
    let after = Scripted {
        after: models(&["other:7b"]),
        ..Scripted::new(&["qwen3:8b"])
    };
    let outcome = remove(&Removed(after), &connection(), "qwen3:8b");
    assert_eq!(
        outcome,
        RemovalOutcome::Removed {
            model: "qwen3:8b".into()
        }
    );
    assert!(outcome.is_removed());

    // The provider says it removed it and still lists it: not a removal.
    let after = Scripted {
        after: models(&["qwen3:8b"]),
        ..Scripted::new(&["qwen3:8b"])
    };
    assert_eq!(
        remove(&Removed(after), &connection(), "qwen3:8b"),
        RemovalOutcome::StillPresent {
            model: "qwen3:8b".into()
        }
    );
    // The request succeeded and the listing could not be read: unknown, never "unchanged".
    let after = Scripted {
        fail_listing_after: true,
        ..Scripted::new(&["qwen3:8b"])
    };
    match remove(&Removed(after), &connection(), "qwen3:8b") {
        RemovalOutcome::Unknown { reason } => assert!(reason.contains("could not be asked")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_refused_removal_is_reported_as_a_refusal() {
    let provider = Scripted {
        fail_removal: Some("model is in use by a running process"),
        ..Scripted::new(&["qwen3:8b"])
    };
    match remove(&provider, &connection(), "qwen3:8b") {
        RemovalOutcome::Refused { reason } => assert!(reason.contains("in use")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_lost_connection_after_the_request_is_an_unknown_outcome_not_a_silent_success() {
    // The removal call fails with a transport error and the listing shows the model still there.
    let provider = Scripted {
        fail_removal: Some("the connection was closed"),
        ..Scripted::new(&["qwen3:8b"])
    };
    match remove(&provider, &connection(), "qwen3:8b") {
        // The listing still has it, so the honest answer is a refusal with the transport's words.
        RemovalOutcome::Refused { reason } => assert!(reason.contains("closed")),
        other => panic!("{other:?}"),
    }
    // And when the listing cannot be read either, the outcome is unknown.
    #[derive(Debug)]
    struct Unreachable;
    impl Provider for Unreachable {
        fn kind(&self) -> &'static str {
            "ollama"
        }
        fn base_url(&self) -> &str {
            "http://127.0.0.1:11434"
        }
        fn list_models(&self) -> Result<Vec<Model>, LlmError> {
            Err(LlmError::new("the server is gone"))
        }
        fn chat(&self, _request: &ChatRequest) -> Result<ChatReply, LlmError> {
            Err(LlmError::new("no"))
        }
        fn model_management(&self) -> ModelManagement {
            ProviderKind::Ollama.model_management()
        }
        fn remove_model(&self, _model: &str) -> Result<(), LlmError> {
            Err(LlmError::new("the connection was closed"))
        }
    }
    match remove(&Unreachable, &connection(), "qwen3:8b") {
        RemovalOutcome::Unknown { reason } => assert!(reason.contains("closed")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn providers_without_removal_and_remote_engines_are_refused() {
    let strata = rc_core::providers::ProviderConnection {
        id: "local".into(),
        kind: ProviderKind::Strata,
        base_url: "http://127.0.0.1:8080".into(),
        ..rc_core::providers::ProviderConnection::default()
    };
    assert_eq!(
        gather(&strata, "m", Ok(Vec::new()), None, Known::default()),
        Err(RemovalRefusal::NotSupported {
            kind: "strata".into()
        })
    );
    assert!(!can_remove(&strata));
    // An Ollama connection pointing at another machine: its store is not this build's to inspect.
    let remote = rc_core::providers::ProviderConnection::new("far", "http://192.168.1.20:11434");
    assert!(matches!(
        gather(&remote, "qwen3:8b", Ok(Vec::new()), None, Known::default()),
        Err(RemovalRefusal::RemoteEngine)
    ));
    assert!(!can_remove(&remote));
    // And an identifier that cannot be a model name never reaches the engine.
    for typed in ["", "a b", "../etc/passwd", "/absolute"] {
        assert!(matches!(
            gather(
                &connection(),
                typed,
                Ok(models(&["x"])),
                None,
                Known::default()
            ),
            Err(RemovalRefusal::BadIdentifier { .. } | RemovalRefusal::NoModel)
        ));
    }
}

#[test]
fn the_routes_a_removal_affects_are_named_with_their_locks() {
    let routes = vec![
        RoutingPreference {
            task: "chat".into(),
            model_ids: vec!["qwen3:8b".into(), "other:7b".into()],
            ..RoutingPreference::default()
        },
        RoutingPreference {
            task: "programming".into(),
            model_ids: vec!["pinned:30b".into(), "qwen3:8b".into()],
            locked: true,
            ..RoutingPreference::default()
        },
        RoutingPreference {
            task: "routine".into(),
            model_ids: vec!["other:7b".into()],
            ..RoutingPreference::default()
        },
    ];
    let uses = route_uses(&routes, "qwen3:8b");
    assert_eq!(uses.len(), 2);
    assert!(uses[0].primary && !uses[0].locked);
    assert_eq!(uses[1].task, "programming");
    assert!(uses[1].locked, "a locked route is reported as locked");
    assert_eq!(uses[1].position, 1);
    assert!(!uses[1].primary);
    // A model no route names affects none.
    assert!(route_uses(&routes, "absent:1b").is_empty());
}
