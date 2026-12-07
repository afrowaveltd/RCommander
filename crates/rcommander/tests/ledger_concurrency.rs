//! The durable allowance under concurrency and reconfiguration (Phase 43.2).
//!
//! The ledger is the one piece of state two threads genuinely share: a worker reservering an answer and
//! the window reading — or re-reading — the limits behind it. These fixtures hold the properties the
//! three-stage dispatch must keep while the UI stops waiting for it:
//!
//! * admission and reservation are atomic against a competing request,
//! * the reservation of a running request is durable and visible while it runs,
//! * saving configuration re-reads the ledger without ever creating a second writable instance,
//! * settling after such a re-read books against the reservation that was taken.

use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::model_catalog::{
    Capability, ModelCatalog, ModelProfile, QuotaPeriod, QuotaWindow, TokenQuota,
};
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_llm::{ChatReply, ChatRequest, LlmError};
use rc_runtime::{DispatchOutcome, DispatchRequest, Dispatcher};
use rcommander::model::Model;
use std::sync::Arc;

/// A backend that answers without a socket, and records how often it was called.
struct Answering {
    calls: std::sync::atomic::AtomicUsize,
}

impl rc_runtime::Backend for Answering {
    fn chat(
        &self,
        resolved: &rc_core::providers::ResolvedModel,
        request: &ChatRequest,
    ) -> Result<ChatReply, LlmError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(ChatReply {
            content: format!("answered by {}", resolved.model_id),
            model: request.model.clone(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(60),
            answer_tokens: Some(40),
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }
}

/// A routed application whose one local model draws on a small hourly pool.
fn model_with_pool(dir: &std::path::Path, tokens: u64) -> Model {
    let mut settings = Settings::default();
    settings.agent.model_catalog = ModelCatalog {
        connections: vec![ProviderConnection {
            id: "local".into(),
            kind: ProviderKind::Ollama,
            base_url: "http://127.0.0.1:11434".into(),
            ..ProviderConnection::default()
        }],
        quotas: vec![TokenQuota {
            id: "pool".into(),
            tokens,
            period: QuotaPeriod::Hour,
            window: QuotaWindow::Rolling,
        }],
        models: vec![ModelProfile {
            id: "local-model".into(),
            connection_id: "local".into(),
            model_id: "qwen3:8b".into(),
            enabled: true,
            local: true,
            capabilities: [Capability::Text].into_iter().collect(),
            quota_ids: vec!["pool".into()],
            ..ModelProfile::default()
        }],
        routes: vec![rc_core::model_catalog::RoutingPreference {
            task: "chat".into(),
            model_ids: vec!["local-model".into()],
            ..rc_core::model_catalog::RoutingPreference::default()
        }],
    };
    let mut model = Model::for_test(settings, Location::local(dir), Location::local(dir));
    model.config_dir_override = Some(dir.to_path_buf());
    model
}

fn request(id: &str) -> DispatchRequest {
    let mut request = DispatchRequest::new(
        id.to_string(),
        "local-model".to_string(),
        vec![rc_llm::Message::user("a question")],
        60,
        40,
    );
    request.task = "chat".into();
    request.requires = [Capability::Text].into_iter().collect();
    request
}

fn dispatcher() -> Dispatcher<Answering> {
    Dispatcher::new(Answering {
        calls: std::sync::atomic::AtomicUsize::new(0),
    })
}

#[test]
fn two_requests_competing_for_one_pool_cannot_both_reserve_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_pool(dir.path(), 120);
    let catalogue = rc_core::ai_configuration::effective_chat_catalogue(
        &model.settings.agent,
        &model.settings.agent.model_catalog,
    );
    let shared = model.quota_ledger().unwrap().unwrap();
    let now = chrono::Local::now().timestamp();

    // Both requests want the whole pool. They are admitted from separate threads, through the one
    // shared ledger, exactly as two workers would.
    let attempt = |id: &'static str,
                   shared: Arc<std::sync::Mutex<rc_core::quota::QuotaLedger>>,
                   catalogue: ModelCatalog| {
        std::thread::spawn(move || {
            let dispatcher = dispatcher();
            let mut guard = shared
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            dispatcher
                .admit(&catalogue, &mut guard, &request(id), now)
                .map(|_| ())
        })
    };
    let first = attempt("one", shared.clone(), catalogue.clone());
    let second = attempt("two", shared.clone(), catalogue.clone());
    let outcomes = [
        first.join().expect("the first admission finished"),
        second.join().expect("the second admission finished"),
    ];
    let admitted = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
    assert_eq!(
        admitted, 1,
        "exactly one request may hold a reservation that exhausts the pool"
    );
    let refused = outcomes
        .iter()
        .find_map(|outcome| match outcome {
            Err(refusal) => match refusal.as_ref() {
                DispatchOutcome::Refused { refusal } => Some(refusal.clone()),
                _ => None,
            },
            _ => None,
        })
        .expect("the other request was refused");
    let text = refused.to_string();
    assert!(
        text.contains("pool") || text.contains("quota"),
        "the refusal names the allowance: {text}"
    );
    // And the ledger holds one reservation, not two.
    let guard = shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert_eq!(guard.outstanding().len(), 1);
}

#[test]
fn a_reservation_is_visible_while_the_request_runs_and_settles_afterwards() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_pool(dir.path(), 1_000);
    let catalogue = rc_core::ai_configuration::effective_chat_catalogue(
        &model.settings.agent,
        &model.settings.agent.model_catalog,
    );
    let shared = model.quota_ledger().unwrap().unwrap();
    let dispatcher = dispatcher();
    let now = chrono::Local::now().timestamp();

    // Stage A: admit and reserve, then let go of the ledger — this is the whole point of the split.
    let admitted = {
        let mut guard = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        dispatcher
            .admit(&catalogue, &mut guard, &request("turn"), now)
            .expect("the request is admitted")
    };
    // Stage B is where a provider takes minutes; the ledger must be readable throughout.
    let guard = shared
        .try_lock()
        .expect("the ledger is free while the request runs");
    assert_eq!(
        guard.outstanding().len(),
        1,
        "the running request's hold is visible"
    );
    drop(guard);
    // Stage C settles against the reservation that was taken.
    let executed = dispatcher.execute(&admitted, &mut |_resolved, chat| {
        Ok(ChatReply {
            content: "answered".into(),
            model: chat.model.clone(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(60),
            answer_tokens: Some(40),
            tool_calls: Vec::new(),
            reasoning: None,
        })
    });
    let outcome = {
        let mut guard = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        dispatcher.settle(&mut guard, admitted, executed)
    };
    match outcome {
        DispatchOutcome::Answered { receipt, .. } => {
            assert_eq!(receipt.charged, Some(100), "the reported usage was booked");
        }
        other => panic!("expected an answer, got {other:?}"),
    }
    let guard = shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert!(
        guard.outstanding().is_empty(),
        "the reservation was settled, not left open"
    );
}

#[test]
fn saving_configuration_keeps_one_writable_ledger_and_its_outstanding_hold() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_pool(dir.path(), 1_000);
    let catalogue = rc_core::ai_configuration::effective_chat_catalogue(
        &model.settings.agent,
        &model.settings.agent.model_catalog,
    );
    let shared = model.quota_ledger().unwrap().unwrap();
    let dispatcher = dispatcher();
    let now = chrono::Local::now().timestamp();
    let admitted = {
        let mut guard = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        dispatcher
            .admit(&catalogue, &mut guard, &request("during-save"), now)
            .expect("the request is admitted")
    };

    // The owner changes the limits while the request runs, and the dialog saves. The ledger must be
    // re-read *in place*: a second instance over the same file would settle into a different record.
    model.settings.agent.model_catalog.quotas[0].tokens = 2_000;
    model.reload_quota_ledger().expect("the limits re-read");

    let after = model.quota_ledger().unwrap().unwrap();
    assert!(
        Arc::ptr_eq(&shared, &after),
        "saving must keep the one instance every thread already holds"
    );
    {
        let guard = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            guard.outstanding().len(),
            1,
            "the running request's hold survived the re-read"
        );
    }

    // And settling still books against it.
    let executed = dispatcher.execute(&admitted, &mut |_resolved, chat| {
        Ok(ChatReply {
            content: "answered".into(),
            model: chat.model.clone(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(60),
            answer_tokens: Some(40),
            tool_calls: Vec::new(),
            reasoning: None,
        })
    });
    let outcome = {
        let mut guard = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        dispatcher.settle(&mut guard, admitted, executed)
    };
    assert!(
        matches!(outcome, DispatchOutcome::Answered { .. }),
        "settlement after a re-read books against the same reservation: {outcome:?}"
    );
    let guard = shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert!(guard.outstanding().is_empty());
    match guard.remaining("pool", chrono::Local::now().timestamp()) {
        rc_core::quota::Remaining::Known { tokens, .. } => assert_eq!(
            tokens, 1_900,
            "the new limit is in force and the usage was recorded once"
        ),
        other => panic!("the allowance should be known after a settled request: {other:?}"),
    }
}

#[test]
fn a_reload_keeps_accounting_that_only_exists_in_memory() {
    // The hazard the old implementation had: it read the ledger file outside the lock and assigned the
    // result, so anything newer than that file was replaced by it. The case where that is visible
    // without any timing luck is a charge the ledger could not save — it exists in memory and nowhere
    // else, and a reload that re-reads the file would throw it away.
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_pool(dir.path(), 1_000);
    let catalogue = rc_core::ai_configuration::effective_chat_catalogue(
        &model.settings.agent,
        &model.settings.agent.model_catalog,
    );
    let shared = model.quota_ledger().unwrap().unwrap();
    let dispatcher = dispatcher();
    let now = chrono::Local::now().timestamp();

    let admitted = {
        let mut guard = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        dispatcher
            .admit(&catalogue, &mut guard, &request("unsaved"), now)
            .expect("the request is admitted")
    };
    // From here the ledger cannot persist, so what follows exists in memory only: the file it wrote
    // during admission still describes an outstanding reservation, and the settled charge is nowhere.
    let blocked = dir.path().join("blocked");
    std::fs::create_dir(&blocked).unwrap();
    {
        let mut guard = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.set_path(&blocked);
    }
    let executed = dispatcher.execute(&admitted, &mut |_resolved, chat| {
        Ok(ChatReply {
            content: "answered".into(),
            model: chat.model.clone(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(60),
            answer_tokens: Some(40),
            tool_calls: Vec::new(),
            reasoning: None,
        })
    });
    let outcome = {
        let mut guard = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        dispatcher.settle(&mut guard, admitted, executed)
    };
    let DispatchOutcome::Answered { receipt, .. } = outcome else {
        panic!("the request should have settled: {outcome:?}");
    };
    assert!(
        receipt.save_error.is_some(),
        "the fixture needs an unsaved charge, and this one could not be written"
    );

    // The owner saves configuration. Whatever the file holds, the memory reading is the true one.
    model.settings.agent.model_catalog.quotas[0].tokens = 5_000;
    model
        .reload_quota_ledger()
        .expect("the limits are re-applied");

    let guard = shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert!(
        guard.outstanding().is_empty(),
        "the settlement that only existed in memory survived: a reload that re-read the file would \
         have restored the reservation it replaced"
    );
    match guard.remaining("pool", chrono::Local::now().timestamp()) {
        rc_core::quota::Remaining::Known { tokens, .. } => assert_eq!(
            tokens, 4_900,
            "the unsaved charge survived the reload, and the new limit is in force"
        ),
        other => panic!("the allowance should be known: {other:?}"),
    }
}
