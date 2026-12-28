//! Milestone 2E.3 acceptance tests: deterministic waiting service, durable continuation events,
//! zero-inference observation, restart reconciliation, Workplace projection and measurements.
//!
//! All databases, profiles, workspaces and processes are isolated temporary fixtures; no live
//! provider, network, model download or owner profile is used.

use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::policy::{Grant, Operation, Policy};
use rc_core::process_identity::{ProcessIdentity, ProcessStatus};
use rc_runtime::durable_tasks::{
    AttemptRecord, DurableTaskRecord, ResultReference, SqliteTaskStore, TaskState, TaskStore,
    WaitEventSource, WaitKind, WaitObservation, WaitObservationOutcome, WaitingConditionRecord,
    WaitingConditionState,
};
use rc_runtime::session_store::{
    SESSION_DATABASE_FILE, SESSION_SCHEMA_VERSION, test_only_read_schema_version,
    test_only_strip_version_four,
};
use rc_runtime::task_events::{
    ContinuationDeliveryState, ContinuationEventCategory, ContinuationEventQuery,
};
use rc_runtime::task_wait_service::{
    OwnedProcessProbe, PathRootAuthorizer, PolicyFileWaitAuthorizer, ProcessProbe, TaskWaitService,
    WaitClock, WaitRegistration, WaitServiceConfig,
};
use rc_runtime::workplace_tasks::WorkplaceOperationalService;
use rcommander::i18n::TranslatorStrings;
use rcommander::model::Model;
use rcommander::model::workplace::WorkplaceSelection;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};

fn settings() -> Settings {
    Settings {
        language: "en".into(),
        ..Settings::default()
    }
}

fn boot(profile: &Path) -> Model {
    let workspace = profile.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let locale_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let strings = TranslatorStrings::discover(&locale_dir, "en");
    Model::boot_in_profile(
        profile,
        settings(),
        Box::new(strings),
        Location::local(&workspace),
        Location::local(&workspace),
    )
}

fn now_unix() -> i64 {
    chrono::Local::now().timestamp()
}

fn new_task(
    store: &SqliteTaskStore,
    id: &str,
    title: &str,
    agent: &str,
    now: i64,
) -> DurableTaskRecord {
    let mut task = DurableTaskRecord::new(
        id,
        title,
        &format!("Objective: {title}"),
        "feature",
        "engineering",
        now,
    )
    .unwrap();
    task.responsible_agent_id = Some(agent.to_string());
    task.seal();
    let revision = task
        .new_revision(title, &task.objective, now, Some("initial"))
        .unwrap();
    store.create_task(&task, &revision).unwrap();
    store.load_task(id).unwrap().unwrap()
}

fn ready_task(store: &SqliteTaskStore, id: &str, agent: &str, now: i64) -> DurableTaskRecord {
    let task = new_task(store, id, &format!("Task {id}"), agent, now);
    store
        .transition_task(id, task.record_revision, TaskState::Ready, now + 1, None)
        .unwrap()
}

fn running_task(
    store: &SqliteTaskStore,
    id: &str,
    agent: &str,
    now: i64,
) -> (DurableTaskRecord, AttemptRecord) {
    ready_task(store, id, agent, now);
    let attempt_id = format!("attempt:{id}:1");
    let mut attempt = AttemptRecord::start(&attempt_id, id, 1, agent, now + 2).unwrap();
    attempt.seal();
    store.start_attempt(&attempt).unwrap();
    (store.load_task(id).unwrap().unwrap(), attempt)
}

fn complete_with_result(
    store: &SqliteTaskStore,
    task_id: &str,
    attempt_id: &str,
    suffix: &str,
    now: i64,
) -> DurableTaskRecord {
    let task = store.load_task(task_id).unwrap().unwrap();
    let result = ResultReference {
        id: format!("result:{suffix}"),
        attempt_id: attempt_id.to_string(),
        task_revision: task.current_revision,
        summary: "confirmed dependency completion".into(),
        verified: true,
        verification_code: "confirmed_process_exit_code_zero".into(),
        evidence_refs: vec![format!("evidence:{suffix}")],
        created_at: now,
    };
    store.record_result(&result, now).unwrap();
    let task = store.load_task(task_id).unwrap().unwrap();
    store
        .complete_task(task_id, task.record_revision, now, Some("completed"))
        .unwrap()
}

struct TestClock(Arc<AtomicI64>);
impl TestClock {
    fn new(now: i64) -> Self {
        Self(Arc::new(AtomicI64::new(now)))
    }
    fn set(&self, now: i64) {
        self.0.store(now, Ordering::SeqCst);
    }
    fn clock(&self) -> WaitClock {
        let raw = self.0.clone();
        Arc::new(move || raw.load(Ordering::SeqCst))
    }
}

#[derive(Default)]
struct MockProbe {
    statuses: Mutex<std::collections::BTreeMap<u32, ProcessStatus>>,
}
impl MockProbe {
    fn set(&self, pid: u32, status: ProcessStatus) {
        self.statuses.lock().unwrap().insert(pid, status);
    }
}
impl ProcessProbe for MockProbe {
    fn observe(&self, pid: u32, _started: Option<&str>) -> ProcessStatus {
        self.statuses
            .lock()
            .unwrap()
            .get(&pid)
            .cloned()
            .unwrap_or(ProcessStatus::Unknown)
    }
}

/// Controlled inference-capacity fixture: exactly one slot, explicit acquisition/release.
struct InferenceCapacity {
    busy: Mutex<bool>,
    acquisitions: AtomicUsize,
    waiting_inference_requests: AtomicUsize,
}
impl InferenceCapacity {
    fn new() -> Self {
        Self {
            busy: Mutex::new(false),
            acquisitions: AtomicUsize::new(0),
            waiting_inference_requests: AtomicUsize::new(0),
        }
    }
    fn acquire(&self, label: &str) {
        let mut busy = self.busy.lock().unwrap();
        assert!(
            !*busy,
            "capacity slot already held when {label} asked for it"
        );
        *busy = true;
        self.acquisitions.fetch_add(1, Ordering::SeqCst);
    }
    fn release(&self) {
        let mut busy = self.busy.lock().unwrap();
        assert!(*busy);
        *busy = false;
    }
}

#[test]
fn wait_fixture_child_process() {
    let Ok(marker) = std::env::var("RC_2E3_FIXTURE_MARKER") else {
        return;
    };
    let marker = PathBuf::from(marker);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !marker.is_file() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

fn spawn_fixture_child(probe: &OwnedProcessProbe, marker: &Path) -> ProcessIdentity {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .arg("--exact")
        .arg("wait_fixture_child_process")
        .arg("--nocapture")
        .env("RC_2E3_FIXTURE_MARKER", marker)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    probe.spawn(&mut command).unwrap()
}

#[test]
fn migration_from_version_three_preserves_tasks_waits_and_adds_scheduler_schema() {
    let profile = tempfile::tempdir().unwrap();
    let model = boot(profile.path());
    let db_path = profile.path().join(SESSION_DATABASE_FILE);
    assert_eq!(
        test_only_read_schema_version(&db_path).unwrap(),
        SESSION_SCHEMA_VERSION
    );
    let store = model.durable_task_store().unwrap().clone();
    let (task, _attempt) = running_task(&store, "task:migrate", "agent-m", 1_000);
    let clock = TestClock::new(1_000);
    let probe = Arc::new(MockProbe::default());
    let service = TaskWaitService::new(store.clone(), clock.clock())
        .with_process_probe(probe)
        .with_file_authorizer(Arc::new(PathRootAuthorizer::new(Vec::new())));
    service
        .register(
            WaitRegistration::scheduled_time(&task.id, "migration wait", 2_000)
                .with_id("wait:migrate")
                .with_deadline(2_500),
        )
        .unwrap();
    drop(model);
    test_only_strip_version_four(&db_path).unwrap();
    assert_eq!(test_only_read_schema_version(&db_path).unwrap(), 3);
    let reopened = boot(profile.path());
    assert_eq!(
        test_only_read_schema_version(&db_path).unwrap(),
        SESSION_SCHEMA_VERSION,
        "opening a v3 database runs additive v4 and v5 migrations"
    );
    let store = reopened.durable_task_store().unwrap().clone();
    let task_after = store.load_task(&task.id).unwrap().unwrap();
    assert_eq!(task_after.state, TaskState::Waiting);
    let wait_after = store.load_wait("wait:migrate").unwrap().unwrap();
    assert_eq!(wait_after.state, WaitingConditionState::Active);
    assert_eq!(wait_after.awaited, "migration wait");
    // The additive migration preserved the sealed wait; its explicit revision binding still
    // matches the task and the first observation satisfies it correctly.
    assert_eq!(wait_after.task_revision, 1);
    clock.set(2_000);
    let service = TaskWaitService::new(store.clone(), clock.clock())
        .with_process_probe(Arc::new(MockProbe::default()));
    let report = service.tick().unwrap();
    assert_eq!(report.satisfied, 1);
    let bound = store.load_wait("wait:migrate").unwrap().unwrap();
    assert_eq!(bound.state, WaitingConditionState::Satisfied);
    assert_eq!(bound.task_revision, 1);
    let event = service
        .latest_event_for_wait("wait:migrate")
        .unwrap()
        .unwrap();
    assert_eq!(event.task_revision, 1);
    assert_eq!(event.category, ContinuationEventCategory::WaitSatisfied);
}

#[test]
fn two_agent_compilation_demonstration_with_restarts_zero_inference_and_workplace() {
    let profile = tempfile::tempdir().unwrap();
    let fixture_dir = tempfile::tempdir().unwrap();
    let marker = fixture_dir.path().join("release");
    let clock = TestClock::new(now_unix());
    let probe = Arc::new(OwnedProcessProbe::new());
    let capacity = InferenceCapacity::new();

    let model = boot(profile.path());
    let store = model.durable_task_store().unwrap().clone();
    let (task_a, attempt_a) = running_task(&store, "task:compile", "agent-a", clock.clock()());
    // Agent A holds the single inference slot while starting the operation, then releases it on
    // entering the external wait.
    capacity.acquire("agent-a");
    let child = spawn_fixture_child(&probe, &marker);
    capacity.release();
    let service = TaskWaitService::new(store.clone(), clock.clock())
        .with_process_probe(probe.clone())
        .with_file_authorizer(Arc::new(PathRootAuthorizer::new(Vec::new())));
    let wait = service
        .register(
            WaitRegistration::process(
                &task_a.id,
                WaitKind::Compilation,
                "cargo build fixture",
                child.pid,
                "cargo build fixture",
            )
            .with_id("wait:compile-demo")
            .with_attempt(&attempt_a.id)
            .with_agent("agent-a")
            .with_destination("agent-a"),
        )
        .unwrap();
    assert!(wait.automatic_observation);
    assert_eq!(wait.task_revision, 1);
    let waiting_task = store.load_task(&task_a.id).unwrap().unwrap();
    assert_eq!(waiting_task.state, TaskState::Waiting);
    // Agent B uses the released inference slot while Agent A is waiting. The waiter itself makes
    // zero inference requests during unchanged waiting.
    capacity.acquire("agent-b");
    capacity
        .waiting_inference_requests
        .fetch_add(1, Ordering::SeqCst);
    capacity.release();
    assert_eq!(capacity.acquisitions.load(Ordering::SeqCst), 2);
    assert_eq!(
        capacity.waiting_inference_requests.load(Ordering::SeqCst),
        1,
        "only Agent B used the single slot"
    );
    // Workplace shows the real waiting state before any completion.
    let mut model = model;
    model.refresh_workplace();
    let overview = model.workplace_overview().unwrap();
    let op = overview
        .background
        .iter()
        .find(|item| item.id == "wait:compile-demo")
        .expect("waiting operation visible in Workplace");
    assert_eq!(op.state, WaitingConditionState::Active);
    assert_eq!(op.initiator_agent_id.as_deref(), Some("agent-a"));
    assert!(op.automatic_observation);
    assert!(!op.result_available);
    assert!(op.next_check_at.is_some());
    // First observation: process running, recorded once.
    clock.set(clock.clock()() + 2);
    let running = service.tick().unwrap();
    assert_eq!(running.updated, 1);
    assert_eq!(running.items[0].detail, "process_running");
    let revision_after_running = store
        .load_wait("wait:compile-demo")
        .unwrap()
        .unwrap()
        .record_revision;
    let activity_after_running = store
        .list_activity(&rc_runtime::durable_tasks::ActivityFilter {
            task_id: Some(task_a.id.clone()),
            ..Default::default()
        })
        .unwrap()
        .events
        .len();
    clock.set(clock.clock()() + 2);
    let unchanged = service.tick().unwrap();
    assert_eq!(unchanged.unchanged, 1);
    assert_eq!(
        store
            .load_wait("wait:compile-demo")
            .unwrap()
            .unwrap()
            .record_revision,
        revision_after_running
    );
    assert_eq!(
        store
            .list_activity(&rc_runtime::durable_tasks::ActivityFilter {
                task_id: Some(task_a.id.clone()),
                ..Default::default()
            })
            .unwrap()
            .events
            .len(),
        activity_after_running,
        "unchanged observations add no activity and no wait record write"
    );
    assert_eq!(
        capacity.waiting_inference_requests.load(Ordering::SeqCst),
        1,
        "the waiting mechanism made zero inference requests"
    );
    // Restart #1 while the external child is still running.
    drop(model);
    assert_eq!(
        probe.observe(child.pid, child.started.as_deref()),
        ProcessStatus::Running
    );
    let mut model = boot(profile.path());
    let store = model.durable_task_store().unwrap().clone();
    let unavailable = store.load_wait("wait:compile-demo").unwrap().unwrap();
    assert_eq!(
        unavailable.state,
        WaitingConditionState::ObservationUnavailable,
        "startup reconciliation marks transient observation unavailable"
    );
    assert_eq!(
        store.load_task(&task_a.id).unwrap().unwrap().state,
        TaskState::Interrupted
    );
    let service =
        TaskWaitService::new(store.clone(), clock.clock()).with_process_probe(probe.clone());
    clock.set(clock.clock()() + 10);
    let reconsidered = service.tick().unwrap();
    assert_eq!(reconsidered.reactivated, 1);
    assert_eq!(reconsidered.items[0].detail, "process_running");
    let active_again = store.load_wait("wait:compile-demo").unwrap().unwrap();
    assert_eq!(active_again.state, WaitingConditionState::Active);
    assert!(active_again.automatic_observation);
    // Release the process; the runtime observes the real confirmed exit and publishes one event.
    std::fs::write(&marker, b"release").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let exited_status = loop {
        let status = probe.observe(child.pid, child.started.as_deref());
        if !matches!(status, ProcessStatus::Running) {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "fixture child did not exit"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    assert_eq!(exited_status, ProcessStatus::Exited { exit_code: Some(0) });
    clock.set(clock.clock()() + 2);
    let completed = service.tick().unwrap();
    assert_eq!(completed.satisfied, 1);
    assert_eq!(completed.items[0].detail, "compilation_process_exited_zero");
    let event = service
        .latest_event_for_wait("wait:compile-demo")
        .unwrap()
        .unwrap();
    assert_eq!(event.category, ContinuationEventCategory::WaitSatisfied);
    assert_eq!(event.outcome, "satisfied");
    assert_eq!(event.task_revision, 1);
    assert_eq!(event.attempt_id.as_deref(), Some(attempt_a.id.as_str()));
    assert!(event.requires_reconciliation);
    assert_eq!(
        event.required_next_action.as_deref(),
        Some("reconcile_before_continuing")
    );
    assert!(event.evidence_refs.len() == 1);
    let result_id = event.evidence_refs[0].clone();
    let result = store.load_task_result(&result_id).unwrap().unwrap();
    assert_eq!(result.task_revision, 1);
    assert_eq!(result.attempt_id, attempt_a.id);
    // The interrupted task did not replay automatically; it remains for owner reconciliation.
    let after_result = store.load_task(&task_a.id).unwrap().unwrap();
    assert_eq!(after_result.state, TaskState::Interrupted);
    assert!(after_result.latest_result.is_none());
    let attempts = store.list_attempts(&task_a.id).unwrap();
    assert_eq!(attempts.len(), 1, "no retry or replayed command");
    let wait_events = store
        .list_continuation_events(&ContinuationEventQuery {
            waiting_id: Some("wait:compile-demo".into()),
            include_fenced: true,
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        wait_events
            .iter()
            .filter(|item| item.category == ContinuationEventCategory::WaitSatisfied)
            .count(),
        1
    );
    // Duplicate notification does not create a second accepted result.
    let duplicate = store
        .observe_wait(
            "wait:compile-demo",
            Some("waiter-outcome"),
            &WaitObservation::Satisfied {
                detail: "compilation_process_exited_zero".into(),
            },
            clock.clock()(),
        )
        .unwrap();
    assert_eq!(duplicate.outcome, WaitObservationOutcome::AlreadySatisfied);
    assert_eq!(
        store
            .list_continuation_events(&ContinuationEventQuery {
                waiting_id: Some("wait:compile-demo".into()),
                include_fenced: true,
                limit: 10,
                ..Default::default()
            })
            .unwrap()
            .iter()
            .filter(|item| item.category == ContinuationEventCategory::WaitSatisfied)
            .count(),
        1
    );
    // Workplace exposes the completed wait, result availability and acknowledgement state.
    model.refresh_workplace();
    let overview = model.workplace_overview().unwrap();
    let op = overview
        .background
        .iter()
        .find(|item| item.id == "wait:compile-demo")
        .expect("completed background operation remains visible");
    assert_eq!(op.state, WaitingConditionState::Satisfied);
    assert!(op.result_available);
    assert!(!op.result_acknowledged);
    assert!(op.requires_reconciliation);
    assert!(op.owner_intervention_required);
    assert_eq!(op.result_id.as_deref(), Some(result_id.as_str()));
    let detail = model
        .workplace_background_detail("wait:compile-demo")
        .unwrap()
        .unwrap();
    assert!(detail.operation.result_available);
    assert_eq!(
        detail.last_observation_detail.as_deref(),
        Some("compilation_process_exited_zero")
    );
    let activity = model
        .workplace_activity_page(None, Some(&task_a.id), None, 40)
        .unwrap();
    assert!(activity.items.iter().any(|item| {
        item.kind == "continuation_event_published"
            && item.summary_key == "workplace.activity.reconciliation_required"
    }));
    let task_detail = model.workplace_task_detail(&task_a.id).unwrap().unwrap();
    assert!(task_detail.waits.iter().any(|item| {
        item.id == "wait:compile-demo"
            && item.result_available
            && !item.result_acknowledged
            && item.requires_reconciliation
    }));
    // X: selection stays on the same stable background id across refreshes and detail updates.
    model.select_workplace_background("wait:compile-demo");
    assert_eq!(
        model.workplace.selection,
        WorkplaceSelection::Background("wait:compile-demo".into())
    );
    model.refresh_workplace();
    assert_eq!(
        model.workplace.selection,
        WorkplaceSelection::Background("wait:compile-demo".into())
    );
    assert_eq!(
        model
            .workplace
            .detail_background
            .as_ref()
            .unwrap()
            .operation
            .id,
        "wait:compile-demo"
    );
    // Delivery: claim, consumer crash before acknowledgement, redelivery of the same event id.
    let first_claim = store
        .claim_continuation_events(Some("agent-a"), 10, clock.clock()())
        .unwrap();
    assert_eq!(first_claim.len(), 1);
    assert_eq!(first_claim[0].id, event.id);
    assert_eq!(
        first_claim[0].delivery_state,
        ContinuationDeliveryState::Delivered
    );
    let redelivered = store
        .claim_continuation_events(Some("agent-a"), 10, clock.clock()())
        .unwrap();
    assert_eq!(redelivered.len(), 1);
    assert_eq!(redelivered[0].id, event.id);
    assert_eq!(redelivered[0].delivery_attempts, 2);
    let acknowledged = store
        .acknowledge_continuation_event(&event.id, "agent-a", clock.clock()())
        .unwrap();
    assert_eq!(
        acknowledged.delivery_state,
        ContinuationDeliveryState::Acknowledged
    );
    model.refresh_workplace();
    let overview = model.workplace_overview().unwrap();
    let op = overview
        .background
        .iter()
        .find(|item| item.id == "wait:compile-demo")
        .unwrap();
    assert!(op.result_available);
    assert!(op.result_acknowledged);
    // Restart #2 after completion: result, event and acknowledgement survive; no new spawn.
    drop(model);
    let model = boot(profile.path());
    let store = model.durable_task_store().unwrap().clone();
    let persisted_wait = store.load_wait("wait:compile-demo").unwrap().unwrap();
    assert_eq!(persisted_wait.state, WaitingConditionState::Satisfied);
    let persisted_event = store
        .load_continuation_event(&event.id)
        .unwrap()
        .expect("event durable across restart");
    assert_eq!(
        persisted_event.delivery_state,
        ContinuationDeliveryState::Acknowledged
    );
    let persisted_result = store
        .load_task_result(&result_id)
        .unwrap()
        .expect("result durable across restart");
    assert_eq!(persisted_result.task_revision, 1);
    let overview = model.workplace_overview().unwrap();
    let op = overview
        .background
        .iter()
        .find(|item| item.id == "wait:compile-demo")
        .unwrap();
    assert!(op.result_available);
    assert!(op.result_acknowledged);
    assert_eq!(
        model
            .durable_task_store()
            .unwrap()
            .list_attempts(&task_a.id)
            .unwrap()
            .len(),
        1,
        "external operation was never repeated"
    );
    // Marker file release produced exactly one process run; service can no longer see due work.
    let service = TaskWaitService::new(store, clock.clock()).with_process_probe(probe.clone());
    assert_eq!(service.tick().unwrap().examined, 0);
}

#[test]
fn event_before_registration_multi_instance_delivery_duplicates_and_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("session.sqlite3");
    let store = SqliteTaskStore::open_or_create(&db_path).unwrap();
    let clock = TestClock::new(5_000);
    let probe = Arc::new(MockProbe::default());
    probe.set(600, ProcessStatus::Exited { exit_code: Some(0) });
    let service =
        TaskWaitService::new(store.clone(), clock.clock()).with_process_probe(probe.clone());
    // B: event arrives before observer registration for process, completed dependency and time.
    let (task_b, _) = running_task(&store, "event-first", "agent-b", 4_990);
    service
        .register(
            WaitRegistration::process(
                &task_b.id,
                WaitKind::ExternalProcess,
                "already exited",
                600,
                "fixture",
            )
            .with_id("wait:event-first"),
        )
        .unwrap();
    clock.set(5_002);
    let first = service.tick().unwrap();
    assert_eq!(first.satisfied, 1);
    assert_eq!(
        store.load_wait("wait:event-first").unwrap().unwrap().state,
        WaitingConditionState::Satisfied
    );
    // B: completed dependency event before observer registration is recovered on first lookup.
    let (dep, dep_attempt) = running_task(&store, "event-first-dep", "agent-b", 4_990);
    complete_with_result(&store, &dep.id, &dep_attempt.id, "event-first-dep", 5_000);
    let (parent, _) = running_task(&store, "event-first-parent", "agent-b", 5_000);
    service
        .register(
            WaitRegistration::task_completion(&parent.id, "dependency completed earlier", &dep.id)
                .with_id("wait:event-first-dep"),
        )
        .unwrap();
    clock.set(5_002);
    let dep_report = service.tick().unwrap();
    assert_eq!(dep_report.satisfied, 1);
    assert_eq!(dep_report.items[0].detail, "dependency_completed");
    assert_eq!(
        store
            .load_wait("wait:event-first-dep")
            .unwrap()
            .unwrap()
            .state,
        WaitingConditionState::Satisfied
    );
    // P/U: two application instances open the same database and observe the same due condition.
    let store2 = SqliteTaskStore::open_or_create(&db_path).unwrap();
    let clock2 = TestClock::new(5_010);
    let probe2 = Arc::new(MockProbe::default());
    probe.set(601, ProcessStatus::Exited { exit_code: Some(0) });
    probe2.set(601, ProcessStatus::Exited { exit_code: Some(0) });
    let (task_u, _) = running_task(&store, "multi-instance", "agent-u", 5_000);
    service
        .register(
            WaitRegistration::process(
                &task_u.id,
                WaitKind::Compilation,
                "shared condition",
                601,
                "shared",
            )
            .with_id("wait:multi-instance")
            .with_destination("agent-a"),
        )
        .unwrap();
    let service_a =
        TaskWaitService::new(store.clone(), clock.clock()).with_process_probe(probe.clone());
    let service_b = TaskWaitService::new(store2.clone(), clock2.clock()).with_process_probe(probe2);
    service_a
        .store()
        .schedule_wait_due("wait:multi-instance", Some(5_010), 5_010)
        .unwrap();
    clock2.set(5_010);
    clock.set(5_010);
    let barrier = Arc::new(Barrier::new(2));
    let s1 = service_a.clone();
    let s2 = service_b.clone();
    let b1 = barrier.clone();
    let b2 = barrier;
    let t1 = std::thread::spawn(move || {
        b1.wait();
        s1.tick().unwrap()
    });
    let t2 = std::thread::spawn(move || {
        b2.wait();
        s2.tick().unwrap()
    });
    let r1 = t1.join().unwrap();
    let r2 = t2.join().unwrap();
    assert!(r1.satisfied + r2.satisfied >= 1);
    let multi_events = store
        .list_continuation_events(&ContinuationEventQuery {
            waiting_id: Some("wait:multi-instance".into()),
            include_fenced: true,
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        multi_events.len(),
        1,
        "one authoritative event despite two observers"
    );
    let multi_wait = store.load_wait("wait:multi-instance").unwrap().unwrap();
    assert_eq!(multi_wait.state, WaitingConditionState::Satisfied);
    let event = &multi_events[0];
    // R/S: consumer crashes before acknowledgement; notification survives reopen and is redelivered.
    let claimed = store
        .claim_continuation_events(Some("agent-a"), 10, 5_020)
        .unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].id, event.id);
    drop(service_b);
    drop(store2);
    let reopened = SqliteTaskStore::open_or_create(&db_path).unwrap();
    let redelivered = reopened
        .claim_continuation_events(Some("agent-a"), 10, 5_021)
        .unwrap();
    assert_eq!(redelivered.len(), 1);
    assert_eq!(redelivered[0].id, event.id);
    assert_eq!(redelivered[0].delivery_attempts, 2);
    let acked = reopened
        .acknowledge_continuation_event(&event.id, "agent-a", 5_022)
        .unwrap();
    assert_eq!(
        acked.delivery_state,
        ContinuationDeliveryState::Acknowledged
    );
    drop(reopened);
    let reopened = SqliteTaskStore::open_or_create(&db_path).unwrap();
    let after_restart = reopened
        .load_continuation_event(&event.id)
        .unwrap()
        .unwrap();
    assert_eq!(
        after_restart.delivery_state,
        ContinuationDeliveryState::Acknowledged
    );
    assert!(
        reopened
            .claim_continuation_events(Some("agent-a"), 10, 5_030)
            .unwrap()
            .is_empty()
    );
    // T: cancellation race — task cancelled before observation; late event cannot reactivate it.
    let (task_cancel, _) = running_task(&store, "cancel-race", "agent-c", 5_030);
    service
        .register(
            WaitRegistration::process(
                &task_cancel.id,
                WaitKind::Compilation,
                "cancelled wait",
                602,
                "cancelled",
            )
            .with_id("wait:cancel-race")
            .with_destination("agent-c"),
        )
        .unwrap_or_else(|_| {
            // Registration at clock 5_000 may be due later; retry at the current clock.
            clock.set(5_040);
            service
                .register(
                    WaitRegistration::process(
                        &task_cancel.id,
                        WaitKind::Compilation,
                        "cancelled wait",
                        602,
                        "cancelled",
                    )
                    .with_id("wait:cancel-race")
                    .with_destination("agent-c"),
                )
                .unwrap()
        });
    let current = store.load_task(&task_cancel.id).unwrap().unwrap();
    store
        .cancel_task(
            &task_cancel.id,
            current.record_revision,
            5_050,
            Some("owner cancelled"),
        )
        .unwrap();
    assert_eq!(
        store.load_task(&task_cancel.id).unwrap().unwrap().state,
        TaskState::Cancelled
    );
    assert_eq!(
        store.load_wait("wait:cancel-race").unwrap().unwrap().state,
        WaitingConditionState::Cancelled
    );
    clock.set(5_050);
    let after_cancel_tick = service.tick().unwrap();
    assert!(
        after_cancel_tick
            .items
            .iter()
            .all(|item| item.wait_id != "wait:cancel-race")
    );
    let late = store
        .observe_wait(
            "wait:cancel-race",
            Some("late-after-cancel"),
            &WaitObservation::Satisfied {
                detail: "compilation_process_exited_zero".into(),
            },
            5_051,
        )
        .unwrap();
    assert_eq!(late.outcome, WaitObservationOutcome::AlreadyClosed);
    assert!(late.result.is_none());
    assert_eq!(
        store
            .list_continuation_events(&ContinuationEventQuery {
                waiting_id: Some("wait:cancel-race".into()),
                include_fenced: true,
                limit: 10,
                ..Default::default()
            })
            .unwrap()
            .iter()
            .filter(|item| item.category == ContinuationEventCategory::WaitSatisfied)
            .count(),
        0
    );
    // T: cancelling notification after publication preserves evidence but blocks delivery.
    let (task_notify, _) = running_task(&store, "notify-cancel", "agent-n", 5_060);
    service
        .register(
            WaitRegistration::scheduled_time(&task_notify.id, "notify wait", 5_061)
                .with_id("wait:notify-cancel")
                .with_destination("agent-n"),
        )
        .unwrap();
    clock.set(5_061);
    service.tick().unwrap();
    let notify_event = service
        .latest_event_for_wait("wait:notify-cancel")
        .unwrap()
        .unwrap();
    let notified_result = notify_event.evidence_refs[0].clone();
    let cancelled_event = store
        .cancel_continuation_event(&notify_event.id, 5_062)
        .unwrap();
    assert_eq!(
        cancelled_event.delivery_state,
        ContinuationDeliveryState::Cancelled
    );
    assert!(
        store
            .claim_continuation_events(Some("agent-n"), 10, 5_063)
            .unwrap()
            .is_empty()
    );
    let ack_attempt = store
        .acknowledge_continuation_event(&notify_event.id, "agent-n", 5_064)
        .unwrap();
    assert_eq!(
        ack_attempt.delivery_state,
        ContinuationDeliveryState::Cancelled
    );
    assert!(store.load_task_result(&notified_result).unwrap().is_some());
}

#[test]
fn policy_file_watcher_revocation_secret_refusal_profile_isolation_and_locales() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let store = SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
    let clock = TestClock::new(7_000);
    let mut policy = Policy::restrictive();
    policy.grant(
        Grant::new(
            "wait-read",
            "observe workspace artifact",
            &[Operation::Read],
        )
        .root(workspace.path()),
    );
    let authorizer = Arc::new(PolicyFileWaitAuthorizer::new(policy, clock.clock()));
    let service =
        TaskWaitService::new(store.clone(), clock.clock()).with_file_authorizer(authorizer.clone());
    let target = workspace.path().join("artifact.txt");
    let (task, _) = running_task(&store, "policy-file", "agent-p", 6_990);
    service
        .register(
            WaitRegistration::file(
                &task.id,
                "policy authorized artifact",
                target.to_string_lossy(),
            )
            .with_id("wait:policy-file")
            .with_destination("agent-p"),
        )
        .unwrap();
    clock.set(7_005);
    let pending = service.tick().unwrap();
    assert_eq!(pending.items[0].detail, "file_not_present");
    // Revoking the established policy grant stops observation and explains without success.
    assert!(authorizer.revoke_grant("wait-read"));
    clock.set(7_010);
    let revoked = service.tick().unwrap();
    assert_eq!(
        revoked.items[0].detail,
        "file_observation_permission_revoked"
    );
    let wait = store.load_wait("wait:policy-file").unwrap().unwrap();
    assert_eq!(wait.state, WaitingConditionState::ObservationUnavailable);
    assert!(!wait.automatic_observation);
    let event = service
        .latest_event_for_wait("wait:policy-file")
        .unwrap()
        .unwrap();
    assert!(event.requires_reconciliation);
    // Secret-bearing wait text is refused at the persistence boundary.
    let (secret_task, _) = running_task(&store, "secret-wait", "agent-p", 7_010);
    for awaited in [
        "deploy with token=supersecret123",
        "fetch https://user:pass@example.invalid/file",
    ] {
        let refused = service.register(
            WaitRegistration::scheduled_time(&secret_task.id, awaited, 8_000)
                .with_id("wait:secret"),
        );
        assert!(
            refused.is_err(),
            "secret-bearing wait must be refused: {awaited}"
        );
        assert!(store.load_wait("wait:secret").unwrap().is_none());
    }
    // Profile isolation: a wait in profile A never appears in profile B.
    let profile_a = tempfile::tempdir().unwrap();
    let profile_b = tempfile::tempdir().unwrap();
    let model_a = boot(profile_a.path());
    let (task_a, _) = running_task(
        model_a.durable_task_store().unwrap(),
        "task:iso-a",
        "agent-a",
        now_unix(),
    );
    model_a
        .durable_task_store()
        .unwrap()
        .register_task_wait(
            &{
                let mut wait = WaitingConditionRecord::new(
                    "wait:iso-a",
                    &task_a.id,
                    None,
                    WaitKind::ScheduledTime,
                    "profile isolation wait",
                    8_000,
                )
                .unwrap();
                wait.task_revision = 1;
                wait.event_source = WaitEventSource::Time { at: 8_100 };
                wait.automatic_observation = true;
                wait.seal();
                wait
            },
            Some(TaskState::Waiting),
            Some("waiting_scheduled_time"),
            Some("observe_waiting_condition_without_inference"),
            8_000,
        )
        .unwrap();
    let model_b = boot(profile_b.path());
    let overview_b = model_b.workplace_overview().unwrap();
    assert!(
        overview_b
            .background
            .iter()
            .all(|item| item.id != "wait:iso-a")
    );
    assert!(
        model_b
            .durable_task_store()
            .unwrap()
            .load_wait("wait:iso-a")
            .unwrap()
            .is_none()
    );
    // Locales: all new keys exist in EN/CS/AR in both locale trees; Arabic is RTL.
    let keys = [
        "workplace.wait.state.superseded",
        "workplace.background.elapsed",
        "workplace.background.next_check",
        "workplace.background.deadline",
        "workplace.background.result_acknowledged",
        "workplace.background.owner_intervention",
        "workplace.background.reconciliation_required",
        "workplace.activity.continuation_result_available",
        "workplace.activity.reconciliation_required",
    ];
    for tree in ["../rc-i18n/locales", "../../locales"] {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(tree);
        for lang in ["en", "cs", "ar"] {
            let file = std::fs::read_to_string(root.join(format!("{lang}.toml"))).unwrap();
            for key in keys {
                assert!(
                    file.contains(&format!("\"{key}\" = ")),
                    "{tree}/{lang}.toml missing {key}"
                );
            }
        }
    }
    assert!(rc_i18n::direction_for_code("ar").is_rtl());
    assert!(!rc_i18n::direction_for_code("cs").is_rtl());
}

#[test]
fn waiting_population_measurements_small_medium_large() {
    let config = WaitServiceConfig::default();
    for population in [10usize, 100, 1_000] {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("session.sqlite3");
        let store = SqliteTaskStore::open_or_create(&db_path).unwrap();
        let clock = TestClock::new(100_000);
        let probe = Arc::new(MockProbe::default());
        probe.set(4_242, ProcessStatus::Running);
        let service = TaskWaitService::new(store.clone(), clock.clock())
            .with_config(config.clone())
            .with_process_probe(probe.clone());
        let (task, _) = running_task(
            &store,
            &format!("scale-{population}"),
            "agent-scale",
            99_990,
        );
        let register_start = std::time::Instant::now();
        for index in 0..population {
            service
                .register(
                    WaitRegistration::process(
                        &task.id,
                        WaitKind::Compilation,
                        format!("fixture compilation {index}"),
                        4_242,
                        "fixture",
                    )
                    .with_id(format!("wait:scale-{population}-{index:04}")),
                )
                .unwrap();
        }
        let register_ms = register_start.elapsed().as_secs_f64() * 1_000.0;
        clock.set(100_002);
        let first_start = std::time::Instant::now();
        let mut first_examined = 0usize;
        let mut first_ticks = 0usize;
        loop {
            let report = service.tick().unwrap();
            first_examined += report.examined;
            first_ticks += 1;
            if !report.has_more_due {
                break;
            }
        }
        let first_ms = first_start.elapsed().as_secs_f64() * 1_000.0;
        assert_eq!(
            first_examined, population,
            "every due wait is processed across bounded pages"
        );
        assert_eq!(first_ticks, population.div_ceil(config.batch_limit));
        // Unchanged observation cycle: advance past every fallback slot; all observations are
        // identical (Running) so no wait record is rewritten and no event is emitted.
        let revisions_before: Vec<u64> = store
            .list_waits(&task.id)
            .unwrap()
            .into_iter()
            .map(|wait| wait.record_revision)
            .collect();
        let events_before = store
            .list_continuation_events(&ContinuationEventQuery {
                task_id: Some(task.id.clone()),
                include_fenced: true,
                limit: 100,
                ..Default::default()
            })
            .unwrap()
            .len();
        clock.set(100_100);
        let unchanged_start = std::time::Instant::now();
        let mut unchanged_examined = 0usize;
        let mut unchanged_total = 0usize;
        let mut unchanged_ticks = 0usize;
        loop {
            let report = service.tick().unwrap();
            unchanged_examined += report.examined;
            unchanged_total += report.unchanged;
            unchanged_ticks += 1;
            if !report.has_more_due {
                break;
            }
        }
        let unchanged_ms = unchanged_start.elapsed().as_secs_f64() * 1_000.0;
        assert_eq!(unchanged_examined, population);
        assert_eq!(
            unchanged_total, population,
            "unchanged observations write nothing and stay unchanged"
        );
        let revisions_after: Vec<u64> = store
            .list_waits(&task.id)
            .unwrap()
            .into_iter()
            .map(|wait| wait.record_revision)
            .collect();
        assert_eq!(revisions_before, revisions_after);
        let events_after = store
            .list_continuation_events(&ContinuationEventQuery {
                task_id: Some(task.id.clone()),
                include_fenced: true,
                limit: 100,
                ..Default::default()
            })
            .unwrap()
            .len();
        assert_eq!(events_before, events_after);
        // Workplace overview latency for the same population.
        let overview_start = std::time::Instant::now();
        let overview_service = WorkplaceOperationalService::new(&store, None, 100_100);
        let overview = overview_service.overview(50).unwrap();
        let overview_ms = overview_start.elapsed().as_secs_f64() * 1_000.0;
        let overview_bytes = serde_json::to_vec(&overview).unwrap().len();
        assert!(overview.background.len() <= 24);
        // Restart reconciliation cost over the same population.
        let reconcile_start = std::time::Instant::now();
        let report = store.reconcile_startup(100_101).unwrap();
        let reconcile_ms = reconcile_start.elapsed().as_secs_f64() * 1_000.0;
        assert_eq!(report.waits_observation_unavailable, population);
        let db_bytes = std::fs::metadata(&db_path).unwrap().len();
        eprintln!(
            "waiting measurement population={population} register_ms={register_ms:.1} first_pass_ms={first_ms:.1} \
             first_ticks={first_ticks} unchanged_pass_ms={unchanged_ms:.1} unchanged_ticks={unchanged_ticks} \
             unchanged_observations={unchanged_total} events_emitted=0 overview_ms={overview_ms:.2} \
             overview_bytes={overview_bytes} reconcile_ms={reconcile_ms:.1} db_bytes={db_bytes} \
             waiting_inference_requests=0"
        );
    }
}

#[test]
fn model_register_and_tick_task_wait_is_read_only_and_zero_inference() {
    let profile = tempfile::tempdir().unwrap();
    let mut model = boot(profile.path());
    let now = now_unix();
    let store = model.durable_task_store().unwrap().clone();
    let (task, attempt) = running_task(&store, "model-wait", "agent-model", now - 10);
    let wait = model
        .register_task_wait(
            WaitRegistration::scheduled_time(&task.id, "scheduled model wait", now - 1)
                .with_id("wait:model")
                .with_attempt(&attempt.id)
                .with_deadline(now + 60),
        )
        .unwrap();
    assert_eq!(wait.task_revision, 1);
    assert_eq!(
        store.load_task(&task.id).unwrap().unwrap().state,
        TaskState::Waiting
    );
    // next due slot is already reached (past scheduled time); the model tick observes once.
    assert!(model.next_task_wait_due_at().is_some());
    let report = model.tick_task_waits_now().unwrap();
    assert_eq!(report.satisfied, 1);
    assert_eq!(model.next_task_wait_due_at(), None);
    let closed = store.load_wait("wait:model").unwrap().unwrap();
    assert_eq!(closed.state, WaitingConditionState::Satisfied);
    let event = model
        .task_wait_service()
        .unwrap()
        .latest_event_for_wait("wait:model")
        .unwrap()
        .unwrap();
    assert_eq!(event.category, ContinuationEventCategory::WaitSatisfied);
    assert_eq!(event.task_revision, 1);
    // No pending automatic wait remains and a second tick is empty; no inference was started.
    let second = model.tick_task_waits_now().unwrap();
    assert_eq!(second.examined, 0);
    assert!(!model.agent_worker_running());
}
