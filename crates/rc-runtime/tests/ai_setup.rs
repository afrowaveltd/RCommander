use rc_core::config::Agent;
use rc_core::model_catalog::{Capability, ModelProfile, RoutingPreference};
use rc_core::providers::ProviderConnection;
use rc_core::quota::QuotaLedger;
use rc_llm::{ChatReply, ChatRequest, LlmError, Model, ModelDetails, Provider, StreamControl};
use rc_runtime::ai_setup::{
    SetupError, discover, verify, verify_with_connection_confirmation,
    verify_with_model_confirmation,
};
use std::sync::Mutex;

#[derive(Debug)]
struct LocalOllama {
    local: bool,
    requests: Mutex<Vec<ChatRequest>>,
}

impl Provider for LocalOllama {
    fn kind(&self) -> &'static str {
        "ollama"
    }

    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }

    fn list_models(&self) -> Result<Vec<Model>, LlmError> {
        Ok(vec![Model {
            id: "fixture:latest".into(),
            size: Some(1000),
            digest: None,
            parameters: None,
            capabilities: Vec::new(),
            context_tokens: None,
        }])
    }

    fn model_details(&self, _model: &str) -> Result<Option<ModelDetails>, LlmError> {
        Ok(Some(ModelDetails {
            capabilities: vec!["completion".into()],
            local_weights: self.local,
        }))
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        self.requests.lock().unwrap().push(request.clone());
        Ok(ChatReply {
            content: "OK".into(),
            model: request.model.clone(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(4),
            answer_tokens: Some(1),
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }
}

#[test]
fn setup_verifies_the_selected_model_and_only_applies_the_reviewed_catalogue() {
    let provider = LocalOllama {
        local: true,
        requests: Mutex::default(),
    };
    let dir = tempfile::tempdir().unwrap();
    let mut agent = Agent {
        model: "prior:1b".into(),
        ..Agent::default()
    };
    agent.deny_paths.push("/private-fixture".into());
    agent.model_catalog.routes.push(RoutingPreference {
        task: "coding".into(),
        ..RoutingPreference::default()
    });
    let original = agent.clone();
    let mut ledger = QuotaLedger::load_in(dir.path(), &agent.model_catalog).unwrap();
    let models = discover(&provider).unwrap();
    let plan = verify(
        &provider,
        &agent.model_catalog,
        &models[0],
        &mut ledger,
        &StreamControl::default(),
        100,
    )
    .unwrap();
    assert_eq!(agent, original);
    let calls = provider.requests.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].model, "fixture:latest");
    assert!(calls[0].tools.is_empty());
    assert!(calls[0].max_output_tokens.unwrap() <= 64);
    assert!(plan.apply(&mut agent).is_ok());
    assert_eq!(agent.model, original.model);
    assert_eq!(agent.deny_paths, original.deny_paths);
    assert!(!agent.allow_remote_models);
    assert_eq!(
        agent.model_catalog.routes[0],
        original.model_catalog.routes[0]
    );
    let model = &agent.model_catalog.models[0];
    assert!(model.enabled && model.local && model.advertises(Capability::Text));
    assert_eq!(
        agent.model_catalog.routes[1].model_ids,
        std::slice::from_ref(&model.id)
    );

    let mut concurrently_edited = original;
    concurrently_edited.model_catalog.routes.clear();
    assert_eq!(plan.apply(&mut concurrently_edited), Err(SetupError::Stale));
}

#[test]
fn setup_never_generates_with_cloud_or_an_existing_disabled_binding() {
    for local in [false, true] {
        let provider = LocalOllama {
            local,
            requests: Mutex::default(),
        };
        let dir = tempfile::tempdir().unwrap();
        let mut catalog = Agent::default().model_catalog;
        catalog
            .connections
            .push(ProviderConnection::new("home", provider.base_url()));
        catalog.models.push(ModelProfile {
            id: "existing".into(),
            connection_id: "home".into(),
            model_id: "fixture:latest".into(),
            local: true,
            ..ModelProfile::default()
        });
        let mut ledger = QuotaLedger::load_in(dir.path(), &catalog).unwrap();
        let selected = discover(&provider).unwrap().remove(0);
        let result = verify(
            &provider,
            &catalog,
            &selected,
            &mut ledger,
            &StreamControl::default(),
            100,
        );
        assert_eq!(
            result.unwrap_err(),
            if local {
                SetupError::Disabled
            } else {
                SetupError::LocalityUnknown
            }
        );
        assert!(provider.requests.lock().unwrap().is_empty());
        assert!(!ledger.path().unwrap().exists());
    }
}

#[test]
fn setup_repairs_only_the_confirmed_local_model_in_a_reviewed_draft() {
    let provider = LocalOllama {
        local: true,
        requests: Mutex::default(),
    };
    let dir = tempfile::tempdir().unwrap();
    let mut agent = Agent::default();
    let catalog = &mut agent.model_catalog;
    catalog
        .connections
        .push(ProviderConnection::new("home", provider.base_url()));
    catalog.models.push(ModelProfile {
        id: "existing".into(),
        connection_id: "home".into(),
        model_id: "fixture:latest".into(),
        specialties: ["coding".into()].into_iter().collect(),
        context_tokens: Some(8192),
        ..ModelProfile::default()
    });
    let original = agent.clone();
    let selected = discover(&provider).unwrap().remove(0);
    let mut ledger = QuotaLedger::load_in(dir.path(), &original.model_catalog).unwrap();
    let plan = verify_with_model_confirmation(
        &provider,
        &original.model_catalog,
        &selected,
        &mut ledger,
        &StreamControl::default(),
        100,
    )
    .unwrap();
    assert!(plan.model_reclassified);
    assert_eq!(agent, original);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    plan.apply(&mut agent).unwrap();
    let model = &agent.model_catalog.models[0];
    assert!(model.enabled && model.local);
    assert_eq!(model.id, "existing");
    assert_eq!(
        model.specialties,
        original.model_catalog.models[0].specialties
    );
    assert_eq!(model.context_tokens, Some(8192));
    assert_eq!(
        agent.model_catalog.connections,
        original.model_catalog.connections
    );
    assert!(!agent.allow_remote_models);
}

#[test]
fn confirming_a_model_never_enables_a_disabled_connection_or_cloud_weights() {
    for local in [false, true] {
        let provider = LocalOllama {
            local,
            requests: Mutex::default(),
        };
        let dir = tempfile::tempdir().unwrap();
        let mut catalog = Agent::default().model_catalog;
        let mut connection = ProviderConnection::new("home", provider.base_url());
        connection.enabled = false;
        catalog.connections.push(connection);
        let selected = discover(&provider).unwrap().remove(0);
        let mut ledger = QuotaLedger::load_in(dir.path(), &catalog).unwrap();
        let result = verify_with_model_confirmation(
            &provider,
            &catalog,
            &selected,
            &mut ledger,
            &StreamControl::default(),
            100,
        );
        assert_eq!(
            result.unwrap_err(),
            if local {
                SetupError::DisabledConnection
            } else {
                SetupError::LocalityUnknown
            }
        );
        assert!(provider.requests.lock().unwrap().is_empty());
    }
}

#[test]
fn explicit_connection_recovery_is_reviewed_and_never_tests_cloud_weights() {
    for local in [false, true] {
        let provider = LocalOllama {
            local,
            requests: Mutex::default(),
        };
        let dir = tempfile::tempdir().unwrap();
        let mut agent = Agent::default();
        let mut connection = ProviderConnection::new("home", provider.base_url());
        connection.enabled = false;
        agent.model_catalog.connections.push(connection);
        agent.model_catalog.models.push(ModelProfile {
            id: "existing".into(),
            connection_id: "home".into(),
            model_id: "fixture:latest".into(),
            ..ModelProfile::default()
        });
        agent.model_catalog.models.push(ModelProfile {
            id: "other".into(),
            connection_id: "home".into(),
            model_id: "other:latest".into(),
            ..ModelProfile::default()
        });
        let original = agent.clone();
        let selected = discover(&provider).unwrap().remove(0);
        let mut ledger = QuotaLedger::load_in(dir.path(), &agent.model_catalog).unwrap();
        let result = verify_with_connection_confirmation(
            &provider,
            &agent.model_catalog,
            &selected,
            &mut ledger,
            &StreamControl::default(),
            100,
        );
        assert_eq!(agent, original);
        if local {
            let plan = result.unwrap();
            assert!(plan.connection_enabled);
            assert!(plan.model_reclassified);
            assert_eq!(provider.requests.lock().unwrap().len(), 1);
            plan.apply(&mut agent).unwrap();
            assert!(agent.model_catalog.connections[0].enabled);
            assert!(agent.model_catalog.models[0].enabled);
            assert!(agent.model_catalog.models[0].local);
            assert_eq!(
                agent.model_catalog.models[1],
                original.model_catalog.models[1]
            );
            assert!(!agent.allow_remote_models);
        } else {
            assert_eq!(result.unwrap_err(), SetupError::LocalityUnknown);
            assert!(provider.requests.lock().unwrap().is_empty());
        }
    }
}
