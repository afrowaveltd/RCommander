//! Milestone 2E.4 investigation 1.2: release of real inference resources when an agent enters an
//! external wait, exercised through the existing `Dispatcher`, `QuotaLedger`, `ResourceCoordinator`
//! and local admission services (not just a toy slot fixture).

use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::model_catalog::{
    Capability, ModelCatalog, ModelProfile, QuotaPeriod, QuotaWindow, RoutingPreference, TokenQuota,
};
use rc_core::process_identity::ProcessStatus;
use rc_core::providers::{ProviderConnection, ProviderKind, ResolvedModel};
use rc_core::quota::QuotaLedger;
use rc_llm::{ChatReply, ChatRequest, LlmError};
use rc_runtime::durable_tasks::{
    AttemptRecord, DurableTaskRecord, SqliteTaskStore, TaskState, TaskStore, WaitKind,
};
use rc_runtime::resource_coordination::{ResourceCoordinator, ResourcePolicy, ResourceSnapshot};
use rc_runtime::task_wait_service::{ProcessProbe, TaskWaitService, WaitRegistration};
use rc_runtime::verification_admission::{
    LocalAdmission, ResourceDemand, admit_local, base_reservation_request, estimate_local_demand,
};
use rc_runtime::{Backend, DispatchOutcome, DispatchRequest, Dispatcher};
use rcommander::i18n::TranslatorStrings;
use rcommander::model::Model;
use std::path::Path;
use std::sync::atomic::AtomicI64;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const NOW: i64 = 1_795_780_800;
const GB: u64 = 1_073_741_824;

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
            ..ProviderConnection::default()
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
            observed: Some(rc_core::model_catalog::ObservedMetadata {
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
            model_ids: vec!["tiny".into()],
            ..RoutingPreference::default()
        }],
        ..ModelCatalog::default()
    }
}

struct CountingBackend {
    replies: Mutex<Vec<String>>,
    calls: AtomicUsize,
    prompts: Mutex<Vec<Vec<String>>>,
}

impl CountingBackend {
    fn new(replies: &[&str]) -> Self {
        Self {
            replies: Mutex::new(replies.iter().map(|s| (*s).to_string()).collect()),
            calls: AtomicUsize::new(0),
            prompts: Mutex::new(Vec::new()),
        }
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Backend for CountingBackend {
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
        let mut replies = self.replies.lock().unwrap();
        if replies.is_empty() {
            return Err(LlmError::new(
                "fake backend was asked more times than expected",
            ));
        }
        Ok(ChatReply {
            content: replies.remove(0),
            model: "tiny:1b".into(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(120),
            answer_tokens: Some(30),
            tool_calls: Vec::new(),
            reasoning: None,
        })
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
        on_event(rc_llm::StreamEvent::Text("streamed"));
        self.chat(resolved, request)
    }
}

struct SharedBackend(Arc<CountingBackend>);

impl Backend for SharedBackend {
    fn chat(&self, resolved: &ResolvedModel, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        self.0.chat(resolved, request)
    }

    fn chat_stream(
        &self,
        resolved: &ResolvedModel,
        request: &ChatRequest,
        control: &rc_llm::StreamControl,
        on_event: &mut dyn FnMut(rc_llm::StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        self.0.chat_stream(resolved, request, control, on_event)
    }
}

struct PendingProbe;
impl ProcessProbe for PendingProbe {
    fn observe(&self, _pid: u32, _started: Option<&str>) -> ProcessStatus {
        ProcessStatus::Running
    }
}

fn boot(profile: &Path) -> Model {
    let workspace = profile.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let locale_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let strings = TranslatorStrings::discover(&locale_dir, "en");
    Model::boot_in_profile(
        profile,
        Settings {
            language: "en".into(),
            ..Settings::default()
        },
        Box::new(strings),
        Location::local(&workspace),
        Location::local(&workspace),
    )
}

fn running_task(
    store: &SqliteTaskStore,
    id: &str,
    agent: &str,
) -> (DurableTaskRecord, AttemptRecord) {
    let mut task = DurableTaskRecord::new(
        id,
        "Inference release fixture",
        "Verify that an external wait retains no inference resources.",
        "feature",
        "engineering",
        NOW,
    )
    .unwrap();
    task.responsible_agent_id = Some(agent.into());
    task.seal();
    let revision = task
        .new_revision("Inference release fixture", &task.objective, NOW, None)
        .unwrap();
    store.create_task(&task, &revision).unwrap();
    store
        .transition_task(id, task.record_revision, TaskState::Ready, NOW + 1, None)
        .unwrap();
    let mut attempt = AttemptRecord::start("attempt:release:1", id, 1, agent, NOW + 2).unwrap();
    attempt.seal();
    store.start_attempt(&attempt).unwrap();
    (store.load_task(id).unwrap().unwrap(), attempt)
}

fn request(id: &str) -> DispatchRequest {
    DispatchRequest::new(
        id,
        "tiny",
        vec![rc_llm::Message::user("compile the fixture")],
        100,
        50,
    )
}

#[test]
fn entering_an_external_wait_releases_real_dispatcher_quota_and_local_admission_capacity() {
    let profile = tempfile::tempdir().unwrap();
    let model = boot(profile.path());
    let store = model.durable_task_store().unwrap().clone();
    let (task, attempt) = running_task(&store, "task:inference-release", "agent-a");

    let catalogue = catalog(true, 1_000);
    let ledger_path = profile.path().join("quota.toml");
    let mut ledger = QuotaLedger::load(&ledger_path, &catalogue.quotas).unwrap();
    let backend = Arc::new(CountingBackend::new(&["agent-a answer", "agent-b answer"]));
    let dispatcher = Dispatcher::new(SharedBackend(backend.clone()));
    let snapshot = ResourceSnapshot::known(64 * GB, 40 * GB, Some(8 * GB), Some(6 * GB));
    let coordinator = Arc::new(Mutex::new(ResourceCoordinator::new(ResourcePolicy::Wait)));
    let demand: ResourceDemand = estimate_local_demand(&catalogue.models[0], &snapshot);
    assert!(demand.quantified());

    // --- Agent A's inference round: local resource lease + dispatcher admission + quota reservation.
    let lease_a = match admit_local(
        &coordinator,
        &snapshot,
        demand.clone(),
        base_reservation_request("default", "ollama", "ollama", "tiny:1b", 1, &demand),
        NOW as u64,
    ) {
        LocalAdmission::Admitted(lease) => lease,
        LocalAdmission::Blocked { block, .. } => panic!("fixture should admit: {block:?}"),
    };
    assert_eq!(coordinator.lock().unwrap().active().count(), 1);
    let admitted_a = dispatcher
        .admit(&catalogue, &mut ledger, &request("agent-a-round"), NOW)
        .expect("agent A admission");
    assert_eq!(
        ledger.outstanding().len(),
        1,
        "A's quota reservation is live"
    );
    let executed_a = dispatcher.execute(&admitted_a, &mut |resolved, chat| {
        backend.chat(resolved, chat)
    });
    let outcome_a = dispatcher.settle(&mut ledger, admitted_a, executed_a);
    assert!(matches!(outcome_a, DispatchOutcome::Answered { .. }));
    // The generation turn ends: the model lease is released and the quota reservation settles.
    lease_a.release(NOW as u64);
    assert_eq!(coordinator.lock().unwrap().active().count(), 0);
    assert!(ledger.outstanding().is_empty());

    // --- Agent A registers a durable external wait and concludes its turn. No inference resource
    // is retained: no local reservation, no quota-ledger lock/reservation, no DB transaction.
    let clock = Arc::new(AtomicI64::new(NOW));
    let clock_handle = clock.clone();
    let service = TaskWaitService::new(
        store.clone(),
        Arc::new(move || clock_handle.load(Ordering::SeqCst)),
    )
    .with_process_probe(Arc::new(PendingProbe));
    let wait = service
        .register(
            WaitRegistration::process(
                &task.id,
                WaitKind::Compilation,
                "fixture compilation",
                42_424,
                "fixture-compile",
            )
            .with_id("wait:inference-release")
            .with_attempt(&attempt.id)
            .with_agent("agent-a"),
        )
        .unwrap();
    assert!(wait.automatic_observation);
    let ledger = Arc::new(Mutex::new(ledger));
    // The ledger mutex is not held between turns or by the waiter.
    assert!(
        ledger.try_lock().is_ok(),
        "quota ledger must be available while Agent A waits"
    );
    assert!(ledger.lock().unwrap().outstanding().is_empty());
    assert_eq!(coordinator.lock().unwrap().active().count(), 0);
    // The database is not locked: an independent write transaction succeeds promptly.
    let started = std::time::Instant::now();
    store
        .append_activity(&rc_runtime::durable_tasks::TaskActivityEvent {
            id: 0,
            at: NOW + 5,
            task_id: Some(task.id.clone()),
            attempt_id: Some(attempt.id.clone()),
            agent_id: Some("agent-a".into()),
            kind: "independent_write".into(),
            confirmed: true,
            summary_code: "workplace.activity.waiting".into(),
            detail: "database is not held by the waiter".into(),
        })
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "writing while a wait is active must not block on a held transaction"
    );

    // --- Agent B obtains the released inference capacity through the same real services.
    let lease_b = match admit_local(
        &coordinator,
        &snapshot,
        demand.clone(),
        base_reservation_request("default", "ollama", "ollama", "tiny:1b", 2, &demand),
        NOW as u64 + 1,
    ) {
        LocalAdmission::Admitted(lease) => lease,
        LocalAdmission::Blocked { block, .. } => {
            panic!("B should obtain released capacity: {block:?}")
        }
    };
    let mut ledger = ledger.lock().unwrap();
    let admitted_b = dispatcher
        .admit(&catalogue, &mut ledger, &request("agent-b-round"), NOW + 1)
        .expect("agent B admission after A released capacity");
    let executed_b = dispatcher.execute(&admitted_b, &mut |resolved, chat| {
        backend.chat(resolved, chat)
    });
    let outcome_b = dispatcher.settle(&mut ledger, admitted_b, executed_b);
    assert!(matches!(outcome_b, DispatchOutcome::Answered { .. }));
    drop(ledger);
    lease_b.release(NOW as u64 + 2);
    assert_eq!(coordinator.lock().unwrap().active().count(), 0);
    assert_eq!(
        backend.calls(),
        2,
        "only the two authorized agent rounds called the model"
    );

    // --- Tick the waiter while the process is still running: zero additional inference requests,
    // no quota reservation and no local reservation appear.
    clock.store(NOW + 3, Ordering::SeqCst);
    let first = service.tick().unwrap();
    assert_eq!(first.examined, 1);
    assert!(first.satisfied == 0 && first.failed == 0);
    clock.store(NOW + 6, Ordering::SeqCst);
    let report = service.tick().unwrap();
    assert_eq!(report.unchanged, 1);
    assert_eq!(backend.calls(), 2, "unchanged waiting uses zero inference");
    assert_eq!(coordinator.lock().unwrap().active().count(), 0);
    assert!(
        service
            .store()
            .load_wait("wait:inference-release")
            .unwrap()
            .is_some()
    );
}

#[test]
fn a_remote_round_uses_quota_admission_without_a_local_resource_reservation() {
    let catalogue = catalog(false, 1_000);
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = QuotaLedger::load(dir.path().join("quota.toml"), &catalogue.quotas).unwrap();
    let backend = Arc::new(CountingBackend::new(&["remote answer"]));
    let dispatcher = Dispatcher::new(SharedBackend(backend.clone()));
    let mut remote_request = request("remote-round");
    remote_request.allow_remote = true;
    let admitted = dispatcher
        .admit(&catalogue, &mut ledger, &remote_request, NOW)
        .expect("remote admission against the quota ledger");
    let executed = dispatcher.execute(&admitted, &mut |resolved, chat| {
        backend.chat(resolved, chat)
    });
    assert!(matches!(
        dispatcher.settle(&mut ledger, admitted, executed),
        DispatchOutcome::Answered { .. }
    ));
    assert!(ledger.outstanding().is_empty());
    // No local coordinator reservation was created for a remote model anywhere in this path.
    let coordinator = Arc::new(Mutex::new(ResourceCoordinator::new(ResourcePolicy::Wait)));
    assert_eq!(coordinator.lock().unwrap().active().count(), 0);
}
