//! Dispatch tests: the whole path, with no socket anywhere.
//!
//! Every test here answers the same question in a different way: *did anything reach a provider
//! that should not have, and was the allowance booked honestly?* The backend is a fake that records
//! every call, so "no call happened" is an assertion rather than a hope.

use super::*;
use rc_core::model_catalog::{
    ModelProfile, QuotaPeriod, QuotaWindow, RoutingPreference, TokenQuota,
};
use rc_core::providers::ProviderConnection;
use rc_core::quota::{QuotaLedger, Remaining};
use std::sync::Mutex;

/// 2026-11-27T12:00:00Z, so nothing depends on the wall clock.
const NOON: i64 = 1_795_780_800;

/// A backend that answers once and records what it was asked.
struct FakeBackend {
    reply: Mutex<Option<Result<ChatReply, LlmError>>>,
    calls: Mutex<Vec<(String, String, String)>>,
    output_limits: Mutex<Vec<Option<u64>>>,
    thinking: Mutex<Vec<Option<bool>>>,
    reasoning: Mutex<Vec<Option<rc_core::generation::ReasoningControl>>>,
    /// Pieces handed out by `chat_stream` before the answer itself arrives.
    chunks: Vec<String>,
}

impl FakeBackend {
    /// An answer that reports both token counts.
    fn answering(prompt_tokens: u64, answer_tokens: u64) -> FakeBackend {
        FakeBackend::with(Ok(ChatReply {
            content: "answer".into(),
            model: "tiny:1b".into(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(prompt_tokens),
            answer_tokens: Some(answer_tokens),
            tool_calls: Vec::new(),
            reasoning: None,
        }))
    }

    /// An answer that reports no usage at all.
    fn answering_without_usage() -> FakeBackend {
        FakeBackend::with(Ok(ChatReply {
            content: "answer".into(),
            model: "tiny:1b".into(),
            done_reason: Some("stop".into()),
            prompt_tokens: None,
            answer_tokens: None,
            tool_calls: Vec::new(),
            reasoning: None,
        }))
    }

    fn failing(error: LlmError) -> FakeBackend {
        FakeBackend::with(Err(error))
    }

    fn with(reply: Result<ChatReply, LlmError>) -> FakeBackend {
        FakeBackend {
            reply: Mutex::new(Some(reply)),
            calls: Mutex::new(Vec::new()),
            output_limits: Mutex::new(Vec::new()),
            thinking: Mutex::new(Vec::new()),
            reasoning: Mutex::new(Vec::new()),
            chunks: Vec::new(),
        }
    }

    /// An answer that arrives in pieces, like a streaming provider.
    fn streaming(chunks: &[&str], prompt_tokens: u64, answer_tokens: u64) -> FakeBackend {
        FakeBackend {
            chunks: chunks.iter().map(|chunk| (*chunk).to_string()).collect(),
            ..FakeBackend::answering(prompt_tokens, answer_tokens)
        }
    }

    fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

impl Backend for FakeBackend {
    fn chat(&self, resolved: &ResolvedModel, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        self.output_limits
            .lock()
            .unwrap()
            .push(request.max_output_tokens);
        self.thinking.lock().unwrap().push(request.think);
        self.reasoning
            .lock()
            .unwrap()
            .push(request.reasoning.clone());
        self.calls.lock().unwrap().push((
            resolved.connection_id.clone(),
            resolved.provider_model.clone(),
            request.model.clone(),
        ));
        match self.reply.lock().unwrap().take() {
            Some(reply) => reply,
            // A second call in one test means the dispatcher dialed twice; fail loudly.
            None => Err(LlmError::new("the fake backend was asked twice")),
        }
    }

    fn chat_stream(
        &self,
        resolved: &ResolvedModel,
        request: &ChatRequest,
        control: &rc_llm::StreamControl,
        on_event: &mut dyn FnMut(rc_llm::StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        if control.is_cancelled() {
            return Err(LlmError::new("request cancelled"));
        }
        for chunk in &self.chunks {
            on_event(rc_llm::StreamEvent::Activity);
            on_event(rc_llm::StreamEvent::Text(chunk));
        }
        self.chat(resolved, request)
    }
}

/// A catalogue with one model, on this computer when `local` is true and genuinely elsewhere when it
/// is false.
///
/// Locality is derived from evidence now, so "a remote model" has to *be* one: the non-local fixture
/// uses a hosted kind over the Internet rather than a loopback endpoint the code would correctly call
/// on-device.
fn catalog(local: bool, pool_tokens: u64) -> ModelCatalog {
    ModelCatalog {
        connections: vec![ProviderConnection {
            id: "default".into(),
            kind: if local {
                ProviderKind::Ollama
            } else {
                ProviderKind::DeepSeek
            },
            base_url: if local {
                "http://127.0.0.1:11434".into()
            } else {
                "https://api.deepseek.com".into()
            },
            executable: None,
            models_dir: None,
            startup: None,
            account: None,
            quota_group: None,
            account_group: None,
            enabled: true,
        }],
        quotas: vec![TokenQuota {
            id: "pool".into(),
            tokens: pool_tokens,
            period: QuotaPeriod::Hour,
            window: QuotaWindow::Rolling,
        }],
        models: vec![ModelProfile {
            id: "tiny".into(),
            connection_id: "default".into(),
            model_id: "tiny:1b".into(),
            enabled: true,
            local,
            context_tokens: Some(8_192),
            capabilities: [Capability::Text].into_iter().collect(),
            quota_ids: vec!["pool".into()],
            ..ModelProfile::default()
        }],
        routes: vec![RoutingPreference {
            task: "default".into(),
            model_ids: vec!["tiny".into()],
            ..RoutingPreference::default()
        }],
    }
}

/// A ledger backed by a real file in a temporary directory.
fn ledger(dir: &tempfile::TempDir, catalog: &ModelCatalog) -> QuotaLedger {
    QuotaLedger::load(dir.path().join("quota.toml"), &catalog.quotas).unwrap()
}

fn reopened(dir: &tempfile::TempDir, catalog: &ModelCatalog) -> QuotaLedger {
    QuotaLedger::load(dir.path().join("quota.toml"), &catalog.quotas).unwrap()
}

fn request(model_id: &str) -> DispatchRequest {
    DispatchRequest::new("attempt-1", model_id, vec![Message::user("hello")], 100, 50)
}

fn remaining(ledger: &QuotaLedger) -> u64 {
    match ledger.remaining("pool", NOON) {
        Remaining::Known { tokens, .. } => tokens,
        other => panic!("the pool should be known, got {other:?}"),
    }
}

#[test]
fn an_admitted_request_is_reserved_charged_and_reported_with_its_provenance() {
    let catalog = catalog(true, 1_000);
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = ledger(&dir, &catalog);
    let backend = FakeBackend::answering(300, 120);
    let outcome = Dispatcher::new(backend).dispatch(&catalog, &mut ledger, &request("tiny"), NOON);
    let DispatchOutcome::Answered { reply, receipt } = outcome else {
        panic!("an admitted local request answers, got {outcome:?}");
    };
    assert_eq!(reply.content, "answer");
    assert_eq!(reply.model, "tiny:1b");
    assert_eq!(receipt.model_id, "tiny");
    assert_eq!(receipt.connection_id, "default");
    assert_eq!(receipt.provider_model, "tiny:1b");
    assert!(!receipt.remote, "a local model keeps the data here");
    assert_eq!(
        receipt.reserved, 150,
        "the estimate plus the whole output reserve"
    );
    assert_eq!(
        receipt.charged,
        Some(420),
        "the provider's own numbers are booked"
    );
    assert_eq!(receipt.reported_tokens, Some(420));
    assert!(!receipt.usage_missing);
    assert_eq!(receipt.save_error, None);
    // The receipt survives a restart, because it was written to the ledger file.
    let reopened = reopened(&dir, &catalog);
    assert_eq!(remaining(&reopened), 580);
    assert!(
        reopened.outstanding().is_empty(),
        "the reservation was reconciled"
    );
    assert_eq!(reopened.charges("pool").len(), 1);
}

#[test]
fn dispatch_preserves_a_structured_tool_reply_and_accounts_for_it() {
    let catalog = catalog(true, 1_000);
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = ledger(&dir, &catalog);
    let reply = ChatReply {
        content: String::new(),
        model: "provider-label".into(),
        done_reason: Some("tool_calls".into()),
        prompt_tokens: Some(10),
        answer_tokens: Some(5),
        reasoning: None,
        tool_calls: vec![rc_llm::ToolCall::new(
            "notes__read_note",
            serde_json::json!({"id": [1, 2]}),
        )],
    };
    let backend = FakeBackend::with(Ok(reply.clone()));
    let outcome = Dispatcher::new(backend).dispatch(&catalog, &mut ledger, &request("tiny"), NOON);
    let DispatchOutcome::Answered {
        reply: carried,
        receipt,
    } = outcome
    else {
        panic!("expected a tool reply, got {outcome:?}");
    };
    assert_eq!(carried, reply);
    assert_eq!(receipt.provider_model, "tiny:1b");
    assert_eq!(receipt.connection_id, "default");
    assert_eq!(receipt.charged, Some(15));
}

#[test]
fn a_remote_model_without_egress_authorization_never_reaches_the_backend() {
    let catalog = catalog(false, 1_000);
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = ledger(&dir, &catalog);
    let dispatcher = Dispatcher::new(FakeBackend::answering(10, 10));
    let outcome = dispatcher.dispatch(&catalog, &mut ledger, &request("tiny"), NOON);
    assert_eq!(
        outcome,
        DispatchOutcome::Refused {
            refusal: Refusal::RemoteNotAuthorized
        }
    );
    assert_eq!(
        dispatcher.backend().call_count(),
        0,
        "an unauthorized egress never becomes a request"
    );
    assert_eq!(remaining(&ledger), 1_000, "a refusal costs no allowance");
    assert!(ledger.outstanding().is_empty());
    assert!(
        !dir.path().join("quota.toml").exists(),
        "a refusal writes nothing at all"
    );
}

#[test]
fn a_model_that_cannot_be_resolved_is_not_dialed() {
    let catalog = catalog(true, 1_000);
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = ledger(&dir, &catalog);
    let dispatcher = Dispatcher::new(FakeBackend::answering(1, 1));
    let outcome = dispatcher.dispatch(&catalog, &mut ledger, &request("ghost"), NOON);
    assert_eq!(
        outcome,
        DispatchOutcome::Unresolvable {
            error: ResolveError::UnknownModel("ghost".into())
        }
    );
    assert_eq!(dispatcher.backend().call_count(), 0);
}

#[test]
fn a_waiting_pool_refuses_before_the_call_and_proceeds_once_it_expires() {
    let catalog = catalog(true, 1_000);
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = ledger(&dir, &catalog);
    ledger.record_rate_limit("pool", Some(60), NOON);
    let dispatcher = Dispatcher::new(FakeBackend::answering(10, 10));
    let outcome = dispatcher.dispatch(&catalog, &mut ledger, &request("tiny"), NOON);
    assert_eq!(
        outcome,
        DispatchOutcome::Refused {
            refusal: Refusal::QuotaWaiting {
                quota_id: "pool".into(),
                until: NOON + 60,
            }
        }
    );
    assert_eq!(
        dispatcher.backend().call_count(),
        0,
        "waiting means nobody is asked"
    );
    // The wait expires on its own; the next attempt goes through.
    let dispatcher = Dispatcher::new(FakeBackend::answering(10, 10));
    let outcome = dispatcher.dispatch(&catalog, &mut ledger, &request("tiny"), NOON + 60);
    assert!(outcome.is_answered(), "after the wait: {outcome:?}");
    assert_eq!(dispatcher.backend().call_count(), 1);
}

#[test]
fn a_rate_limit_releases_the_allowance_and_blocks_the_next_attempt() {
    let catalog = catalog(true, 1_000);
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = ledger(&dir, &catalog);
    let mut error = LlmError::new("the server answered 429 for /api/chat");
    error.notice = Some(ProviderNotice::new(
        429,
        Some(90),
        "{\"error\":\"slow down\"}",
    ));
    let dispatcher = Dispatcher::new(FakeBackend::failing(error));
    let outcome = dispatcher.dispatch(&catalog, &mut ledger, &request("tiny"), NOON);
    let DispatchOutcome::RateLimited {
        scope,
        until,
        notice,
        receipt,
    } = outcome
    else {
        panic!("a 429 is reported as a wait, got {outcome:?}");
    };
    assert_eq!(scope, "model:tiny");
    assert_eq!(until, NOON + 90);
    assert_eq!(notice.status, 429);
    assert_eq!(notice.retry_after_seconds, Some(90));
    assert_eq!(
        receipt.charged,
        Some(0),
        "a rate limit generates nothing, so it costs nothing"
    );
    assert_eq!(dispatcher.backend().call_count(), 1);
    // The allowance came back and the wait is durable for both scopes.
    let mut reopened = reopened(&dir, &catalog);
    assert_eq!(remaining(&reopened), 1_000);
    assert!(reopened.outstanding().is_empty());
    assert_eq!(reopened.wait_until("model:tiny", NOON), Some(NOON + 90));
    assert_eq!(
        reopened.wait_until("pool", NOON),
        Some(NOON + 90),
        "the shared pool waits too: patience is cheaper than a retry storm"
    );
    // A second attempt inside the wait never reaches a backend, even after a restart.
    let dispatcher = Dispatcher::new(FakeBackend::answering(1, 1));
    let outcome = dispatcher.dispatch(&catalog, &mut reopened, &request("tiny"), NOON + 10);
    assert_eq!(
        outcome,
        DispatchOutcome::Refused {
            refusal: Refusal::ModelWaiting { until: NOON + 90 }
        }
    );
    assert_eq!(dispatcher.backend().call_count(), 0);
}

#[test]
fn missing_usage_is_charged_in_full() {
    let catalog = catalog(true, 1_000);
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = ledger(&dir, &catalog);
    let dispatcher = Dispatcher::new(FakeBackend::answering_without_usage());
    let outcome = dispatcher.dispatch(&catalog, &mut ledger, &request("tiny"), NOON);
    let DispatchOutcome::Answered { receipt, .. } = outcome else {
        panic!("an answer without usage is still an answer, got {outcome:?}");
    };
    assert_eq!(
        receipt.charged,
        Some(150),
        "an unreported request is charged in full"
    );
    assert!(receipt.usage_missing);
    assert_eq!(receipt.reported_tokens, None);
}

#[test]
fn a_transport_failure_after_dispatch_is_charged_conservatively() {
    let catalog = catalog(true, 1_000);
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = ledger(&dir, &catalog);
    let dispatcher = Dispatcher::new(FakeBackend::failing(LlmError::new("connection refused")));
    let outcome = dispatcher.dispatch(&catalog, &mut ledger, &request("tiny"), NOON);
    let DispatchOutcome::Failed { error, receipt, .. } = outcome else {
        panic!("a transport failure is reported as such, got {outcome:?}");
    };
    assert!(error.contains("connection refused"), "message: {error}");
    assert_eq!(
        receipt.charged,
        Some(150),
        "the request may have been processed, so it is not free"
    );
    assert!(receipt.usage_missing);
    assert_eq!(remaining(&reopened(&dir, &catalog)), 850);
}

#[test]
fn a_connection_that_never_opened_is_not_charged_for() {
    // The other half of the conservative rule above, and the one a provider recovery depends on: a
    // refused connection proves the request never reached the provider, so the allowance goes back —
    // otherwise the same question retried on another provider would be paid for twice.
    let catalog = catalog(true, 1_000);
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = ledger(&dir, &catalog);
    let dispatcher = Dispatcher::new(FakeBackend::failing(LlmError {
        message: "the local engine is not reachable".into(),
        notice: None,
        transport: Some(rc_llm::http::HttpErrorKind::Connection),
    }));
    let outcome = dispatcher.dispatch(&catalog, &mut ledger, &request("tiny"), NOON);
    let DispatchOutcome::Failed { receipt, .. } = outcome else {
        panic!("a refused connection is reported as a failure, got {outcome:?}");
    };
    assert_eq!(
        receipt.charged,
        Some(0),
        "nothing was generated, so nothing is charged"
    );
    assert_eq!(
        remaining(&reopened(&dir, &catalog)),
        1_000,
        "the allowance is back for the retry"
    );
    assert!(
        ledger.outstanding().is_empty(),
        "no reservation is left open"
    );
}

#[test]
fn an_unwritable_ledger_stops_the_request_before_any_call() {
    let catalog = catalog(true, 1_000);
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = ledger(&dir, &catalog);
    let blocked = dir.path().join("blocked");
    std::fs::create_dir(&blocked).unwrap();
    ledger.set_path(&blocked);
    let dispatcher = Dispatcher::new(FakeBackend::answering(1, 1));
    let outcome = dispatcher.dispatch(&catalog, &mut ledger, &request("tiny"), NOON);
    let DispatchOutcome::NotPersisted { error } = outcome else {
        panic!("an unrecordable request is not sent, got {outcome:?}");
    };
    assert!(!error.is_empty());
    assert_eq!(
        dispatcher.backend().call_count(),
        0,
        "nothing may leave the machine when its cost cannot be recorded"
    );
    assert!(
        ledger.outstanding().is_empty(),
        "the allowance was released"
    );
    assert_eq!(remaining(&ledger), 1_000);
}

#[test]
fn two_models_sharing_one_account_cannot_overspend_the_same_pool() {
    let mut catalog = catalog(true, 1_000);
    catalog.models.push(ModelProfile {
        id: "big".into(),
        connection_id: "default".into(),
        model_id: "big:7b".into(),
        enabled: true,
        local: true,
        capabilities: [Capability::Text].into_iter().collect(),
        quota_ids: vec!["pool".into()],
        ..ModelProfile::default()
    });
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = ledger(&dir, &catalog);
    let dispatcher = Dispatcher::new(FakeBackend::answering(500, 400));
    let first = dispatcher.dispatch(&catalog, &mut ledger, &request("tiny"), NOON);
    assert_eq!(
        first.receipt().and_then(|receipt| receipt.charged),
        Some(900)
    );
    assert_eq!(remaining(&ledger), 100);
    // The other model draws from the same pool, and the pool is now too small.
    let second = Dispatcher::new(FakeBackend::answering(10, 10));
    let outcome = second.dispatch(&catalog, &mut ledger, &request("big"), NOON);
    assert_eq!(
        outcome,
        DispatchOutcome::Refused {
            refusal: Refusal::QuotaExceeded {
                quota_id: "pool".into(),
                remaining: 100,
                wanted: 150,
            }
        }
    );
    assert_eq!(second.backend().call_count(), 0);
}

#[test]
fn a_streamed_answer_is_forwarded_in_order_and_charged_once() {
    let catalog = catalog(true, 1_000);
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = ledger(&dir, &catalog);
    let dispatcher = Dispatcher::new(FakeBackend::streaming(&["an", "swer"], 300, 120));
    let control = rc_llm::StreamControl::default();
    let mut seen: Vec<String> = Vec::new();
    let mut chunks = 0;
    let outcome = dispatcher.dispatch_stream(
        &catalog,
        &mut ledger,
        &request("tiny"),
        &control,
        &mut |event| match event {
            rc_llm::StreamEvent::Text(text) => {
                chunks += 1;
                seen.push(text.to_string());
            }
            rc_llm::StreamEvent::Activity
            | rc_llm::StreamEvent::Reasoning(_)
            | rc_llm::StreamEvent::LoadDuration(_)
            | rc_llm::StreamEvent::Metrics(_) => {}
        },
        NOON,
    );
    assert_eq!(seen, vec!["an".to_string(), "swer".to_string()]);
    assert_eq!(chunks, 2, "each piece reaches the caller as it arrives");
    let DispatchOutcome::Answered { reply, receipt } = outcome else {
        panic!("a streamed answer still answers, got {outcome:?}");
    };
    assert_eq!(reply.content, "answer");
    assert_eq!(receipt.charged, Some(420));
    assert_eq!(remaining(&reopened(&dir, &catalog)), 580);
}

#[test]
fn a_cancelled_stream_is_charged_because_the_request_was_already_sent() {
    let catalog = catalog(true, 1_000);
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = ledger(&dir, &catalog);
    let dispatcher = Dispatcher::new(FakeBackend::streaming(&["half"], 300, 120));
    let control = rc_llm::StreamControl::default();
    control.cancel();
    let outcome = dispatcher.dispatch_stream(
        &catalog,
        &mut ledger,
        &request("tiny"),
        &control,
        &mut |_| {},
        NOON,
    );
    let DispatchOutcome::Failed { error, receipt, .. } = outcome else {
        panic!("a cancelled request is a failure, got {outcome:?}");
    };
    assert!(error.contains("cancelled"), "message: {error}");
    assert_eq!(
        receipt.charged,
        Some(150),
        "the request was on the wire, so the allowance is not silently returned"
    );
    assert_eq!(dispatcher.backend().call_count(), 0, "nothing was streamed");
}

#[test]
fn the_real_backend_builds_the_provider_from_the_resolved_connection() {
    let catalog = catalog(true, 1_000);
    let resolved = rc_core::providers::resolve(&catalog, "tiny").unwrap();
    let provider = LlmBackend::default().provider(&resolved);
    assert_eq!(provider.kind(), "ollama");
    assert_eq!(provider.base_url(), "http://127.0.0.1:11434");
}

#[test]
fn dispatch_passes_the_reserved_output_limit_to_the_backend() {
    for streaming in [false, true] {
        let catalog = catalog(true, 1000);
        let dir = tempfile::tempdir().unwrap();
        let mut ledger = ledger(&dir, &catalog);
        let dispatcher = Dispatcher::new(FakeBackend::answering(100, 30));
        let mut req = request("tiny");
        req.think = Some(false);
        let result = if streaming {
            dispatcher.dispatch_stream(
                &catalog,
                &mut ledger,
                &req,
                &rc_llm::StreamControl::default(),
                &mut |_| {},
                NOON,
            )
        } else {
            dispatcher.dispatch(&catalog, &mut ledger, &req, NOON)
        };
        assert!(matches!(result, DispatchOutcome::Answered { .. }));
        assert_eq!(
            *dispatcher.backend().output_limits.lock().unwrap(),
            vec![Some(50)]
        );
        assert_eq!(
            *dispatcher.backend().thinking.lock().unwrap(),
            vec![Some(false)]
        );
    }
}

fn resolved_generation(working_context: u64) -> rc_core::generation::ResolvedGeneration {
    use rc_core::generation::*;
    use std::num::NonZeroU64;

    let capabilities = GenerationCapabilities {
        reasoning: Support::Available(ReasoningOptions {
            efforts: vec!["brief".into(), "extended".into()],
            ..ReasoningOptions::default()
        }),
        ..GenerationCapabilities::default()
    };
    let choice = GenerationPreferences {
        working_context: NonZeroU64::new(working_context),
        max_generated: NonZeroU64::new(30),
        reasoning: Some(ReasoningSetting::Effort("extended".into())),
        ..GenerationPreferences::default()
    };
    resolve_generation(
        &capabilities,
        &GenerationLimits::default(),
        Preferences {
            request: Some(&choice),
            ..Preferences::default()
        },
    )
    .unwrap()
}

#[test]
fn dispatch_uses_the_same_resolved_generation_in_the_ledger_and_backend() {
    use rc_core::generation::ReasoningControl;

    for streaming in [false, true] {
        let catalog = catalog(true, 1_000);
        let dir = tempfile::tempdir().unwrap();
        let mut ledger = ledger(&dir, &catalog);
        let backend = FakeBackend::answering(100, 25);
        let dispatcher = Dispatcher::new(backend);
        let resolved = resolved_generation(8192);
        let ordinary = request("tiny");
        let request = ordinary.clone().with_generation(resolved.clone());
        let outcome = if streaming {
            dispatcher.dispatch_stream(
                &catalog,
                &mut ledger,
                &request,
                &rc_llm::StreamControl::default(),
                &mut |_| {},
                NOON,
            )
        } else {
            dispatcher.dispatch(&catalog, &mut ledger, &request, NOON)
        };
        let DispatchOutcome::Answered { receipt, .. } = outcome else {
            panic!("expected an admitted request, got {outcome:?}");
        };
        assert_eq!(receipt.reserved, 130);
        assert_eq!(receipt.charged, Some(125));
        let direct = ChatRequest::new("tiny:1b", ordinary.messages).with_generation(&resolved);
        assert_eq!(
            direct.reasoning,
            Some(ReasoningControl::Effort("extended".into()))
        );
        assert_eq!(
            *dispatcher.backend.reasoning.lock().unwrap(),
            [direct.reasoning]
        );
        assert_eq!(
            *dispatcher.backend.output_limits.lock().unwrap(),
            [direct.max_output_tokens]
        );
    }
}

#[test]
fn a_working_context_refusal_performs_no_reservation_or_provider_call() {
    let catalog = catalog(true, 1000);
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = ledger(&dir, &catalog);
    let dispatcher = Dispatcher::new(FakeBackend::answering(100, 25));
    let request = request("tiny").with_generation(resolved_generation(125));
    assert_eq!(
        dispatcher.dispatch(&catalog, &mut ledger, &request, NOON),
        DispatchOutcome::Refused {
            refusal: Refusal::ContextTooSmall {
                needed: 130,
                available: 125
            },
        }
    );
    assert_eq!(dispatcher.backend.call_count(), 0);
    assert_eq!(remaining(&ledger), 1000);
    assert!(ledger.outstanding().is_empty());
}

#[test]
fn a_tighter_dispatch_ceiling_cannot_consume_the_final_answer_reserve() {
    use rc_core::generation::*;
    use std::num::NonZeroU64;

    let catalog = catalog(true, 1000);
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = ledger(&dir, &catalog);
    let dispatcher = Dispatcher::new(FakeBackend::answering(100, 25));
    let choice = GenerationPreferences {
        reasoning: Some(ReasoningSetting::Budget(NonZeroU64::new(45).unwrap())),
        max_generated: NonZeroU64::new(60),
        answer_reserve: NonZeroU64::new(10),
        ..GenerationPreferences::default()
    };
    let capabilities = GenerationCapabilities {
        reasoning: Support::Available(ReasoningOptions {
            budget: Some(NonZeroU64::MIN..=NonZeroU64::new(100).unwrap()),
            ..ReasoningOptions::default()
        }),
        ..GenerationCapabilities::default()
    };
    let resolved = resolve_generation(
        &capabilities,
        &GenerationLimits::default(),
        Preferences {
            request: Some(&choice),
            ..Preferences::default()
        },
    )
    .unwrap();
    let request = request("tiny").with_generation(resolved);
    assert_eq!(
        dispatcher.dispatch(&catalog, &mut ledger, &request, NOON),
        DispatchOutcome::InvalidGeneration {
            error: GenerationError::ReasoningBudgetDoesNotFit,
        }
    );
    assert_eq!(dispatcher.backend.call_count(), 0);
    assert_eq!(remaining(&ledger), 1000);
    assert!(ledger.outstanding().is_empty());
}

#[test]
fn strata_connections_resolve_to_the_shared_strata_adapter() {
    let mut catalogue = catalog(true, 1000);
    catalogue.connections[0].kind = ProviderKind::parse("strata").unwrap();
    catalogue.connections[0].base_url = "http://127.0.0.1:8080/v1".into();
    let resolved = providers::resolve(&catalogue, "tiny").unwrap();
    let backend = LlmBackend::default();
    let discovery = backend.provider_for_connection(&catalogue.connections[0]);
    let chat = backend.provider(&resolved);
    assert_eq!(discovery.kind(), "strata");
    assert_eq!(chat.kind(), "strata");
    assert_eq!(chat.base_url(), discovery.base_url());
}

#[test]
fn routed_strata_reserves_the_same_budget_it_sends_over_http() {
    use rc_core::generation::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::num::NonZeroU64;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let fixture = std::thread::spawn(move || {
        let routes = [
            (
                "/health",
                r#"{"status":"ok","service":"strata","model":"tiny:1b","loaded":true,"max_context":8192,"family":null}"#,
            ),
            (
                "/v1/models",
                r#"{"data":[{"id":"tiny:1b","owned_by":"strata","status":{"value":"loaded"}}]}"#,
            ),
            (
                "/props",
                r#"{"model_alias":"tiny:1b","is_sleeping":false,"model_path":"/synthetic/weights","build_info":"Strata 0.1.70","chat_template":"{%- if enable_thinking is undefined or enable_thinking is true %}{%- set resolved_reasoning_effort = reasoning_effort|default('xhigh') %}{%- endif %}"}"#,
            ),
            (
                "/v1/chat/completions",
                r#"{"model":"tiny:1b","choices":[{"index":0,"message":{"content":"visible"},"finish_reason":"stop"}],"usage":{"prompt_tokens":100,"completion_tokens":9}}"#,
            ),
        ];
        for (path, response) in routes {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            assert_eq!(first.split_whitespace().nth(1), Some(path));
            let mut size = 0;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header.trim().is_empty() {
                    break;
                }
                if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                    size = value.trim().parse::<usize>().unwrap();
                }
            }
            if size > 0 {
                let mut body = vec![0; size];
                reader.read_exact(&mut body).unwrap();
                let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(json["reasoning_effort"], "none");
                assert_eq!(json["max_tokens"], 30);
            }
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
        }
    });
    let mut catalogue = catalog(true, 1000);
    catalogue.connections[0].kind = ProviderKind::Strata;
    catalogue.connections[0].base_url = base_url;
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = ledger(&dir, &catalogue);
    let mut generation = resolved_generation(8192);
    generation.reasoning = Some(ReasoningControl::Off);
    generation.max_generated = NonZeroU64::new(30);
    let request = request("tiny").with_generation(generation);
    let outcome = Dispatcher::new(LlmBackend {
        timeout: Some(std::time::Duration::from_secs(3)),
        ..LlmBackend::default()
    })
    .dispatch(&catalogue, &mut ledger, &request, NOON);
    let DispatchOutcome::Answered { receipt, reply } = outcome else {
        panic!("expected routed Strata reply, got {outcome:?}");
    };
    fixture.join().unwrap();
    assert_eq!(reply.content, "visible");
    assert_eq!(receipt.reserved, 130);
    assert_eq!(receipt.charged, Some(109));
    assert!(!receipt.remote);
}

#[test]
fn a_cloud_balance_read_is_refused_for_a_connection_that_documents_none() {
    // The refusal is the honest half of the capability contract: a local server has no balance
    // endpoint, so asking it for one would invent a reading. No network call is made.
    let backend = LlmBackend::default();
    let connection = ProviderConnection::new("local", "http://127.0.0.1:11434");
    let error = backend
        .hosted_balance(&connection, &rc_llm::StreamControl::default())
        .unwrap_err();
    assert!(error.contains("Ollama Cloud"), "{error}");
    // A DeepSeek connection has its own reader, so the cloud entry point declines it too.
    let mut deepseek = ProviderConnection::new("deep", "https://api.deepseek.com");
    deepseek.kind = ProviderKind::DeepSeek;
    assert!(
        backend
            .hosted_balance(&deepseek, &rc_llm::StreamControl::default())
            .is_err()
    );
}

#[test]
fn a_cloud_connection_is_built_with_its_credential_and_endpoint() {
    // The provider selection uses the native client for a cloud connection, with the credential from
    // the store keyed by kind, connection and endpoint. The client is constructed, not called.
    let connection = ProviderConnection {
        id: "cloud".into(),
        kind: ProviderKind::OllamaCloud,
        base_url: "https://ollama.com".into(),
        ..ProviderConnection::default()
    };
    let slot = connection.provider_secret_id().unwrap();
    let mut credentials = ProviderCredentials::default();
    credentials.insert(slot, "test-key".into());
    let backend = LlmBackend {
        credentials,
        ..LlmBackend::default()
    };
    let provider = backend.provider_for_connection(&connection);
    assert_eq!(provider.kind(), "ollama");
    // The kind label stays the protocol's name; the connection is what says it is Hosted.
    assert!(connection.is_hosted_kind());
    assert!(connection.needs_credential());
}

/// A continued answer is several requests, so its note must report all of them.
///
/// This is the accounting half of "no duplicate billing": each continuation is admitted, reserved
/// and settled on its own, and the receipt that reports what the answer cost is their sum rather
/// than whichever request happened to be last.
#[test]
fn a_continued_answer_reports_the_sum_of_its_requests() {
    let receipt = |reserved: u64, charged: Option<u64>, reported: Option<u64>| Receipt {
        request_id: "turn-r1".into(),
        model_id: "fixture".into(),
        connection_id: "local".into(),
        provider_model: "fixture:1b".into(),
        remote: false,
        reserved,
        charged,
        usage_missing: false,
        reported_tokens: reported,
        save_error: None,
    };
    let mut total = receipt(100, Some(90), Some(90));
    total.absorb(&receipt(120, Some(30), Some(30)));
    assert_eq!(total.reserved, 220);
    assert_eq!(total.charged, Some(120));
    assert_eq!(total.reported_tokens, Some(120));
    assert!(!total.usage_missing);
    // The identity stays the first round's: that is what the dispatch intent was persisted under.
    assert_eq!(total.request_id, "turn-r1");

    // One request whose usage the provider did not state makes the whole sum an estimate.
    total.absorb(&Receipt {
        usage_missing: true,
        charged: None,
        reported_tokens: None,
        ..receipt(80, None, None)
    });
    assert_eq!(total.reserved, 300);
    assert_eq!(total.charged, None, "an unmeasured request is not guessed");
    assert!(
        total.usage_missing,
        "the note must say the total is reserved"
    );

    // The first durable-write problem is the one reported; a later success does not hide it.
    let mut fresh = receipt(10, Some(10), Some(10));
    fresh.save_error = Some("ledger unavailable".into());
    fresh.absorb(&receipt(10, Some(10), Some(10)));
    assert_eq!(fresh.save_error.as_deref(), Some("ledger unavailable"));
}
