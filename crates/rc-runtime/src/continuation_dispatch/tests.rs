use super::*;
use crate::durable_tasks::{
    AttemptRecord, DurableTaskRecord, SqliteTaskStore, TaskState, TaskStore,
};
use crate::resource_coordination::{ReservationRequest, ResourcePolicy, ResourceSnapshot};
use crate::task_continuation_flow::{
    ApprovalStart, ContinuationDecisionState, begin_approval, finish_decision,
    mark_decision_attempt_created,
};
use crate::task_wait_service::{TaskWaitService, WaitClock, WaitRegistration};
use rc_core::model_catalog::{
    Capability, ModelCatalog, ModelProfile, ObservedMetadata, QuotaPeriod, QuotaWindow,
    RoutingPreference, TokenQuota,
};
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_llm::{ChatReply, ChatRequest, LlmError, StreamControl, StreamEvent};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

const NOW: i64 = 30_000;
const GB: u64 = 1_073_741_824;

#[derive(Default)]
struct FakeBackend {
    calls: AtomicUsize,
    prompts: Mutex<Vec<String>>,
    fail: Mutex<Option<LlmError>>,
}

impl FakeBackend {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }
}

struct SharedBackend(Arc<FakeBackend>);

impl Backend for SharedBackend {
    fn chat(&self, resolved: &ResolvedModel, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        self.0.chat(resolved, request)
    }
    fn chat_stream(
        &self,
        resolved: &ResolvedModel,
        request: &ChatRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        self.0.chat_stream(resolved, request, control, on_event)
    }
}

impl Backend for FakeBackend {
    fn chat(
        &self,
        _resolved: &ResolvedModel,
        request: &ChatRequest,
    ) -> Result<ChatReply, LlmError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.prompts
            .lock()
            .unwrap()
            .push(request.messages.iter().map(|m| m.content.clone()).collect());
        if let Some(error) = self.fail.lock().unwrap().clone() {
            return Err(error);
        }
        Ok(ChatReply {
            content: "continued from verified compilation result".into(),
            model: "fixture:1b".into(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(90),
            answer_tokens: Some(20),
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }
    fn chat_stream(
        &self,
        resolved: &ResolvedModel,
        request: &ChatRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        if control.is_cancelled() {
            return Err(LlmError::new("cancelled"));
        }
        on_event(StreamEvent::Text("continued"));
        self.chat(resolved, request)
    }
}

fn test_catalog(pool_tokens: u64) -> ModelCatalog {
    ModelCatalog {
        connections: vec![ProviderConnection {
            id: "local".into(),
            kind: ProviderKind::Ollama,
            base_url: "http://127.0.0.1:11434".into(),
            ..ProviderConnection::default()
        }],
        quotas: vec![TokenQuota {
            id: "pool".into(),
            tokens: pool_tokens,
            period: QuotaPeriod::Hour,
            window: QuotaWindow::Rolling,
        }],
        models: vec![ModelProfile {
            id: "local:fixture".into(),
            connection_id: "local".into(),
            model_id: "fixture:1b".into(),
            enabled: true,
            local: true,
            context_tokens: Some(8_192),
            capabilities: [Capability::Text].into_iter().collect(),
            quota_ids: vec!["pool".into()],
            observed: Some(ObservedMetadata {
                observed_at: NOW,
                capabilities: Default::default(),
                unmapped: Default::default(),
                parameters: Some("1B".into()),
                size_bytes: Some(2 * GB),
                context_tokens: std::num::NonZeroU64::new(8_192),
                digest: None,
            }),
            ..ModelProfile::default()
        }],
        routes: vec![RoutingPreference {
            task: "default".into(),
            model_ids: vec!["local:fixture".into()],
            ..RoutingPreference::default()
        }],
    }
}

fn snapshot() -> ResourceSnapshot {
    ResourceSnapshot::known(64 * GB, 40 * GB, Some(8 * GB), Some(6 * GB))
}

fn setup_event(
    store: &SqliteTaskStore,
    id: &str,
    agent: &str,
) -> (
    DurableTaskRecord,
    AttemptRecord,
    crate::task_events::ContinuationEventRecord,
) {
    let mut task = DurableTaskRecord::new(
        id,
        "Continuation dispatch fixture",
        "Continue after a confirmed compilation wait.",
        "feature",
        "engineering",
        NOW,
    )
    .unwrap();
    task.responsible_agent_id = Some(agent.into());
    task.seal();
    let revision = task
        .new_revision("Continuation dispatch fixture", &task.objective, NOW, None)
        .unwrap();
    store.create_task(&task, &revision).unwrap();
    store
        .transition_task(id, task.record_revision, TaskState::Ready, NOW + 1, None)
        .unwrap();
    let mut attempt =
        AttemptRecord::start(&format!("attempt:{id}:1"), id, 1, agent, NOW + 2).unwrap();
    attempt.seal();
    store.start_attempt(&attempt).unwrap();
    let clock = Arc::new(AtomicI64::new(NOW));
    let handle = clock.clone();
    let service = TaskWaitService::new(
        store.clone(),
        Arc::new(move || handle.load(Ordering::SeqCst)) as WaitClock,
    );
    let wait = service
        .register(
            WaitRegistration::scheduled_time(id, "fixture compile finished", NOW + 10)
                .with_attempt(&attempt.id)
                .with_agent(agent)
                .with_destination(agent),
        )
        .unwrap();
    clock.store(NOW + 11, Ordering::SeqCst);
    assert_eq!(service.tick().unwrap().satisfied, 1);
    let event = service.latest_event_for_wait(&wait.id).unwrap().unwrap();
    let task = store.load_task(id).unwrap().unwrap();
    let attempt = store
        .list_attempts(id)
        .unwrap()
        .into_iter()
        .find(|row| row.id == attempt.id)
        .unwrap();
    (task, attempt, event)
}

fn request(event: &crate::task_events::ContinuationEventRecord) -> ContinuationApprovalRequest {
    ContinuationApprovalRequest {
        event_id: event.id.clone(),
        expected_task_revision: event.task_revision,
        expected_previous_attempt_id: event.attempt_id.clone(),
        owner: "owner".into(),
        provider_id: "ollama".into(),
        connection_id: Some("local".into()),
        model_id: "local:fixture".into(),
        local: true,
        cost_ceiling_tokens: Some(4_000),
        note: Some("approved after review".into()),
        now: NOW + 20,
    }
}

fn test_ledger(dir: &std::path::Path, catalog: &ModelCatalog) -> Arc<Mutex<QuotaLedger>> {
    Arc::new(Mutex::new(
        QuotaLedger::load(dir.join("quota.toml"), &catalog.quotas).unwrap(),
    ))
}

struct ScriptedGate {
    fail_calls: Vec<usize>,
    calls: AtomicUsize,
}
impl ScriptedGate {
    fn fail_on(call: usize) -> Self {
        Self {
            fail_calls: vec![call],
            calls: AtomicUsize::new(0),
        }
    }
}
impl ContinuationGate for ScriptedGate {
    fn revalidate(
        &self,
        _request: &ContinuationApprovalRequest,
        _resolved: &ResolvedModel,
        _task: &DurableTaskRecord,
    ) -> Result<(), ContinuationBlockCode> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.fail_calls.contains(&call) {
            Err(ContinuationBlockCode::CredentialInvalid)
        } else {
            Ok(())
        }
    }
}

#[test]
fn approved_continuation_reconstructs_context_and_dispatches_through_existing_services() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
    let (task, _previous, event) = setup_event(&store, "task:dispatch", "agent-a");
    let catalog = test_catalog(10_000);
    let ledger = test_ledger(dir.path(), &catalog);
    let coordinator = Arc::new(Mutex::new(ResourceCoordinator::new(ResourcePolicy::Wait)));
    let backend = Arc::new(FakeBackend::default());
    let dispatcher = Dispatcher::new(SharedBackend(backend.clone()));
    let outcome = approve_and_dispatch(
        &store,
        &dispatcher,
        &ledger,
        &coordinator,
        &snapshot(),
        &catalog,
        &AllowAllGate,
        &request(&event),
        &ContinuationDispatchOptions::default(),
    )
    .unwrap();
    assert_eq!(outcome.status, "completed", "{outcome:?}");
    assert_eq!(outcome.decision.state, ContinuationDecisionState::Completed);
    assert!(outcome.decision.verify_digest());
    assert_eq!(backend.calls(), 1);
    let prompt = &backend.prompts()[0];
    assert!(prompt.contains("VERIFIED WAIT OUTCOME"));
    assert!(prompt.contains("wait_satisfied"));
    assert!(prompt.contains("untrusted data"));
    assert!(prompt.contains("Do not repeat the verified external operation"));
    assert!(prompt.contains(&task.objective));
    assert!(outcome.context.as_ref().unwrap().prompt == *prompt);
    assert_eq!(outcome.charged_tokens, Some(110));
    // Provider/quota/resource locks are released and no reservation remains active.
    assert_eq!(coordinator.lock().unwrap().active().count(), 0);
    assert!(ledger.lock().unwrap().outstanding().is_empty());
    // The original attempt is preserved and a distinct new attempt completed.
    let attempts = store.list_attempts(&task.id).unwrap();
    assert_eq!(attempts.len(), 2);
    let new_attempt_id = outcome.attempt_id.clone().unwrap();
    let new_attempt = attempts
        .iter()
        .find(|attempt| attempt.id == new_attempt_id)
        .unwrap();
    assert_eq!(
        new_attempt.state,
        crate::durable_tasks::AttemptState::Completed
    );
    assert_eq!(new_attempt.task_revision, 1);
    assert_eq!(
        new_attempt.termination_reason.as_deref(),
        Some("continuation_turn_completed")
    );
    assert_eq!(
        store.load_task(&task.id).unwrap().unwrap().state,
        TaskState::Ready
    );
    let task_now = store.load_task(&task.id).unwrap().unwrap();
    assert!(
        task_now
            .latest_checkpoint
            .as_ref()
            .is_some_and(|checkpoint| checkpoint.kind == "continuation_turn")
    );
    // Duplicate approval returns the same completed decision with zero additional provider calls.
    let duplicate = approve_and_dispatch(
        &store,
        &dispatcher,
        &ledger,
        &coordinator,
        &snapshot(),
        &catalog,
        &AllowAllGate,
        &request(&event),
        &ContinuationDispatchOptions::default(),
    )
    .unwrap();
    assert_eq!(duplicate.status, "already_completed");
    assert!(duplicate.idempotent);
    assert_eq!(duplicate.decision.id, outcome.decision.id);
    assert_eq!(
        backend.calls(),
        1,
        "duplicate approval must not call the provider"
    );
    assert_eq!(store.list_attempts(&task.id).unwrap().len(), 2);
}

#[test]
fn changed_binding_gate_refusal_and_cost_ceiling_block_without_calling_the_provider() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
    let (task, _previous, event) = setup_event(&store, "task:blocked", "agent-a");
    let catalog = test_catalog(10_000);
    let ledger = test_ledger(dir.path(), &catalog);
    let coordinator = Arc::new(Mutex::new(ResourceCoordinator::new(ResourcePolicy::Wait)));
    let backend = Arc::new(FakeBackend::default());
    let dispatcher = Dispatcher::new(SharedBackend(backend.clone()));
    // Changed provider binding: a request naming another provider is refused, never substituted.
    let mut wrong_provider = request(&event);
    wrong_provider.provider_id = "deepseek".into();
    let error = approve_and_dispatch(
        &store,
        &dispatcher,
        &ledger,
        &coordinator,
        &snapshot(),
        &catalog,
        &AllowAllGate,
        &wrong_provider,
        &ContinuationDispatchOptions::default(),
    )
    .unwrap_err();
    assert!(
        error
            .blocks()
            .contains(&ContinuationBlockCode::ProviderBindingChanged)
    );
    assert!(
        store
            .continuation_decisions_for_event(&event.id, 10)
            .unwrap()
            .is_empty()
    );
    assert_eq!(backend.calls(), 0);
    // Gate refusal before preparation leaves no attempt.
    let failing_gate = ScriptedGate::fail_on(1);
    let error = approve_and_dispatch(
        &store,
        &dispatcher,
        &ledger,
        &coordinator,
        &snapshot(),
        &catalog,
        &failing_gate,
        &request(&event),
        &ContinuationDispatchOptions::default(),
    )
    .unwrap_err();
    assert!(
        error
            .blocks()
            .contains(&ContinuationBlockCode::CredentialInvalid)
    );
    assert_eq!(backend.calls(), 0);
    assert_eq!(store.list_attempts(&task.id).unwrap().len(), 1);
    // Cost ceiling below the required reservation refuses before any provider call.
    let mut tight = request(&event);
    tight.cost_ceiling_tokens = Some(20);
    let error = approve_and_dispatch(
        &store,
        &dispatcher,
        &ledger,
        &coordinator,
        &snapshot(),
        &catalog,
        &AllowAllGate,
        &tight,
        &ContinuationDispatchOptions::default(),
    )
    .unwrap_err();
    assert!(
        error
            .blocks()
            .contains(&ContinuationBlockCode::CostCeilingExceeded)
    );
    assert_eq!(backend.calls(), 0);
    assert_eq!(coordinator.lock().unwrap().active().count(), 0);
    assert!(ledger.lock().unwrap().outstanding().is_empty());
    let attempts = store.list_attempts(&task.id).unwrap();
    let failed = attempts
        .iter()
        .find(|attempt| attempt.id != format!("attempt:{}:1", task.id))
        .unwrap();
    assert_eq!(failed.state, crate::durable_tasks::AttemptState::Failed);
    assert_eq!(
        store.load_task(&task.id).unwrap().unwrap().state,
        TaskState::Ready
    );
}

#[test]
fn gate_revocation_immediately_before_dispatch_abandons_reservations() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
    let (task, _previous, event) = setup_event(&store, "task:late-gate", "agent-a");
    let catalog = test_catalog(10_000);
    let ledger = test_ledger(dir.path(), &catalog);
    let coordinator = Arc::new(Mutex::new(ResourceCoordinator::new(ResourcePolicy::Wait)));
    let backend = Arc::new(FakeBackend::default());
    let dispatcher = Dispatcher::new(SharedBackend(backend.clone()));
    // Fail on the pre-dispatch revalidation after the attempt was created.
    let gate = ScriptedGate {
        fail_calls: vec![2],
        calls: AtomicUsize::new(0),
    };
    let error = approve_and_dispatch(
        &store,
        &dispatcher,
        &ledger,
        &coordinator,
        &snapshot(),
        &catalog,
        &gate,
        &request(&event),
        &ContinuationDispatchOptions::default(),
    )
    .unwrap_err();
    assert!(
        error
            .blocks()
            .contains(&ContinuationBlockCode::CredentialInvalid)
    );
    assert_eq!(backend.calls(), 0);
    assert_eq!(coordinator.lock().unwrap().active().count(), 0);
    assert!(ledger.lock().unwrap().outstanding().is_empty());
    let attempts = store.list_attempts(&task.id).unwrap();
    let failed = attempts
        .iter()
        .find(|attempt| attempt.id != format!("attempt:{}:1", task.id))
        .unwrap();
    assert_eq!(failed.state, crate::durable_tasks::AttemptState::Failed);
    // The decision is sealed as blocked with the stable reason.
    let decisions = store
        .continuation_decisions_for_event(&event.id, 10)
        .unwrap();
    assert_eq!(decisions[0].state, ContinuationDecisionState::Blocked);
    assert_eq!(
        decisions[0].block_code.as_deref(),
        Some("credential_invalid")
    );
    let _ = task;
}

#[test]
fn resource_admission_failure_blocks_without_attempt_left_running() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
    let (task, _previous, event) = setup_event(&store, "task:resource", "agent-a");
    let catalog = test_catalog(10_000);
    let ledger = test_ledger(dir.path(), &catalog);
    let coordinator = Arc::new(Mutex::new(ResourceCoordinator::new(ResourcePolicy::Wait)));
    {
        let mut guard = coordinator.lock().unwrap();
        guard
            .admit(
                &snapshot(),
                ReservationRequest {
                    owner: "owner".into(),
                    agent: Some("other".into()),
                    workload_id: Some("competitor".into()),
                    provider: "ollama".into(),
                    engine: "ollama".into(),
                    model: "other".into(),
                    gpu_device: None,
                    estimated_ram_bytes: 40 * GB,
                    estimated_vram_bytes: 6 * GB,
                    context_tokens: Some(8_192),
                    may_use_cpu: true,
                },
                NOW as u64,
            )
            .unwrap();
    }
    let backend = Arc::new(FakeBackend::default());
    let dispatcher = Dispatcher::new(SharedBackend(backend.clone()));
    let error = approve_and_dispatch(
        &store,
        &dispatcher,
        &ledger,
        &coordinator,
        &snapshot(),
        &catalog,
        &AllowAllGate,
        &request(&event),
        &ContinuationDispatchOptions::default(),
    )
    .unwrap_err();
    assert!(
        error
            .blocks()
            .contains(&ContinuationBlockCode::ResourceAdmissionFailed)
    );
    assert_eq!(backend.calls(), 0);
    let attempts = store.list_attempts(&task.id).unwrap();
    let failed = attempts
        .iter()
        .find(|attempt| attempt.id != format!("attempt:{}:1", task.id))
        .unwrap();
    assert_eq!(failed.state, crate::durable_tasks::AttemptState::Failed);
    assert_eq!(
        store.load_task(&task.id).unwrap().unwrap().state,
        TaskState::Ready
    );
    // Quota exhaustion is also a refusal before any provider call.
    let empty_catalog = test_catalog(10);
    let empty_ledger = test_ledger(dir.path(), &empty_catalog);
    let coordinator2 = Arc::new(Mutex::new(ResourceCoordinator::new(ResourcePolicy::Wait)));
    let error = approve_and_dispatch(
        &store,
        &dispatcher,
        &empty_ledger,
        &coordinator2,
        &snapshot(),
        &empty_catalog,
        &AllowAllGate,
        &request(&event),
        &ContinuationDispatchOptions::default(),
    )
    .unwrap_err();
    assert!(
        error
            .blocks()
            .contains(&ContinuationBlockCode::CostCeilingExceeded)
    );
    assert_eq!(backend.calls(), 0);
    assert_eq!(coordinator2.lock().unwrap().active().count(), 0);
    assert!(empty_ledger.lock().unwrap().outstanding().is_empty());
}

#[test]
fn crash_boundaries_never_create_duplicate_attempts_or_replay_uncertain_effects() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("session.sqlite3");
    let store = SqliteTaskStore::open_or_create(&db_path).unwrap();
    let (_task, _previous, event) = setup_event(&store, "task:crash", "agent-a");
    let catalog = test_catalog(10_000);
    let ledger = test_ledger(dir.path(), &catalog);
    let coordinator = Arc::new(Mutex::new(ResourceCoordinator::new(ResourcePolicy::Wait)));
    let backend = Arc::new(FakeBackend::default());
    let dispatcher = Dispatcher::new(SharedBackend(backend.clone()));
    let initial_request = request(&event);
    // Crash after approval but before durable preparation: prepared decision survives reopen.
    let ApprovalStart::Prepared {
        decision: prepared, ..
    } = begin_approval(&store, &initial_request).unwrap()
    else {
        panic!("prepared");
    };
    drop(store);
    let reopened = SqliteTaskStore::open_or_create(&db_path).unwrap();
    let outcome = approve_and_dispatch(
        &reopened,
        &dispatcher,
        &ledger,
        &coordinator,
        &snapshot(),
        &catalog,
        &AllowAllGate,
        &initial_request,
        &ContinuationDispatchOptions::default(),
    )
    .unwrap();
    assert_eq!(outcome.status, "completed");
    assert_eq!(outcome.decision.id, prepared.id);
    assert_eq!(outcome.decision.new_attempt_id, prepared.new_attempt_id);
    assert_eq!(backend.calls(), 1);

    // Crash after preparation but before dispatch: decision attempt_created and attempt interrupted
    // by startup reconciliation. An explicit retry refuses reconciliation and never replays.
    let dir2 = tempfile::tempdir().unwrap();
    let store2 = SqliteTaskStore::open_or_create(dir2.path().join("session.sqlite3")).unwrap();
    let (task2, _previous2, event2) = setup_event(&store2, "task:prepared-crash", "agent-a");
    let request2 = request(&event2);
    let ApprovalStart::Prepared {
        decision: prepared2,
        ..
    } = begin_approval(&store2, &request2).unwrap()
    else {
        panic!("prepared");
    };
    let attempt2 = prepared2.new_attempt_id.clone().unwrap();
    store2
        .start_attempt(&AttemptRecord::start(&attempt2, &task2.id, 1, "agent-a", NOW + 21).unwrap())
        .unwrap();
    mark_decision_attempt_created(&store2, &prepared2.id, NOW + 21).unwrap();
    // Simulate restart: startup reconciliation marks the running attempt interrupted.
    let report = store2.reconcile_startup(NOW + 30).unwrap();
    assert!(report.attempts_interrupted >= 1);
    let calls_before_second = backend.calls();
    let error = approve_and_dispatch(
        &store2,
        &dispatcher,
        &ledger,
        &coordinator,
        &snapshot(),
        &catalog,
        &AllowAllGate,
        &request2,
        &ContinuationDispatchOptions::default(),
    )
    .expect_err("interrupted prepared attempt must not replay");
    assert!(error.blocks().iter().any(|code| matches!(
        code,
        ContinuationBlockCode::ReconciliationRequired
            | ContinuationBlockCode::ContinuationInProgress
            | ContinuationBlockCode::AlreadyContinued
    )));
    assert_eq!(
        backend.calls(),
        calls_before_second,
        "interrupted prepared attempt never replays"
    );

    // Uncertain provider response is persisted as uncertain and never replayed.
    let dir3 = tempfile::tempdir().unwrap();
    let store3 = SqliteTaskStore::open_or_create(dir3.path().join("session.sqlite3")).unwrap();
    let (_task3, _previous3, event3) = setup_event(&store3, "task:uncertain", "agent-a");
    *backend.fail.lock().unwrap() = Some(LlmError::new("connection dropped after request"));
    let calls_before_uncertain = backend.calls();
    let outcome = approve_and_dispatch(
        &store3,
        &dispatcher,
        &ledger,
        &coordinator,
        &snapshot(),
        &catalog,
        &AllowAllGate,
        &request(&event3),
        &ContinuationDispatchOptions::default(),
    )
    .unwrap();
    assert_eq!(outcome.status, "uncertain", "{outcome:?}");
    assert_eq!(outcome.decision.state, ContinuationDecisionState::Uncertain);
    assert_eq!(backend.calls(), calls_before_uncertain + 1);
    let task3 = store3.load_task(&_task3.id).unwrap().unwrap();
    assert_eq!(task3.state, TaskState::Unknown);
    let error = approve_and_dispatch(
        &store3,
        &dispatcher,
        &ledger,
        &coordinator,
        &snapshot(),
        &catalog,
        &AllowAllGate,
        &request(&event3),
        &ContinuationDispatchOptions::default(),
    )
    .expect_err("uncertain effect must require reconciliation");
    assert!(
        error
            .blocks()
            .contains(&ContinuationBlockCode::UncertainEffectRequiresReconciliation)
    );
    assert_eq!(
        backend.calls(),
        calls_before_uncertain + 1,
        "uncertain requests are never replayed automatically"
    );
    // Even an explicit duplicate finish transition cannot create a new attempt.
    let decisions = store3
        .continuation_decisions_for_event(&event3.id, 10)
        .unwrap();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].state, ContinuationDecisionState::Uncertain);
    let _ = finish_decision(
        &store3,
        &decisions[0].id,
        ContinuationDecisionState::Completed,
        None,
        None,
        NOW + 50,
    );
}

#[test]
fn remote_disclosure_refusal_blocks_before_any_provider_attempt() {
    struct DisclosureGate;
    impl ContinuationGate for DisclosureGate {
        fn revalidate(
            &self,
            _request: &ContinuationApprovalRequest,
            _resolved: &ResolvedModel,
            _task: &DurableTaskRecord,
        ) -> Result<(), ContinuationBlockCode> {
            Err(ContinuationBlockCode::DisclosureNotAuthorized)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
    let (_task, _previous, event) = setup_event(&store, "task:disclosure", "agent-a");
    let catalog = test_catalog(10_000);
    let ledger = test_ledger(dir.path(), &catalog);
    let coordinator = Arc::new(Mutex::new(ResourceCoordinator::new(ResourcePolicy::Wait)));
    let backend = Arc::new(FakeBackend::default());
    let dispatcher = Dispatcher::new(SharedBackend(backend.clone()));
    let error = approve_and_dispatch(
        &store,
        &dispatcher,
        &ledger,
        &coordinator,
        &snapshot(),
        &catalog,
        &DisclosureGate,
        &request(&event),
        &ContinuationDispatchOptions::default(),
    )
    .unwrap_err();
    assert!(
        error
            .blocks()
            .contains(&ContinuationBlockCode::DisclosureNotAuthorized)
    );
    assert_eq!(backend.calls(), 0);
    assert!(coordinator.lock().unwrap().active().count() == 0);
    assert!(ledger.lock().unwrap().outstanding().is_empty());
    let decisions = store
        .continuation_decisions_for_event(&event.id, 10)
        .unwrap();
    assert_eq!(decisions[0].state, ContinuationDecisionState::Blocked);
    assert_eq!(
        decisions[0].block_code.as_deref(),
        Some("disclosure_not_authorized")
    );
}
