use super::*;
use crate::durable_tasks::{
    AttemptRecord, AttemptState, DurableTaskRecord, SqliteTaskStore, TaskStore,
};
use crate::task_events::ContinuationEventCategory;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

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
    statuses: Mutex<BTreeMap<u32, (Option<String>, ProcessStatus)>>,
}

impl MockProbe {
    fn set(&self, pid: u32, started: Option<&str>, status: ProcessStatus) {
        self.statuses
            .lock()
            .unwrap()
            .insert(pid, (started.map(str::to_string), status));
    }

    fn set_started(&self, pid: u32, started: Option<&str>) {
        let mut statuses = self.statuses.lock().unwrap();
        let status = statuses
            .get(&pid)
            .map(|(_, status)| status.clone())
            .unwrap_or(ProcessStatus::Unknown);
        statuses.insert(pid, (started.map(str::to_string), status));
    }
}

impl ProcessProbe for MockProbe {
    fn observe(&self, pid: u32, started: Option<&str>) -> ProcessStatus {
        let statuses = self.statuses.lock().unwrap();
        let Some((expected, status)) = statuses.get(&pid) else {
            return ProcessStatus::Unknown;
        };
        if let (Some(expected), Some(actual)) = (started, expected.as_deref())
            && expected != actual
        {
            return ProcessStatus::Replaced;
        }
        status.clone()
    }
}

fn open_store(dir: &tempfile::TempDir) -> SqliteTaskStore {
    SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap()
}

fn running_task(
    store: &SqliteTaskStore,
    suffix: &str,
    agent: &str,
    now: i64,
) -> (DurableTaskRecord, AttemptRecord) {
    let id = format!("task:{suffix}");
    let title = format!("Task {suffix}");
    let objective = format!("Objective for {suffix}");
    let mut task =
        DurableTaskRecord::new(&id, &title, &objective, "feature", "engineering", now).unwrap();
    task.responsible_agent_id = Some(agent.to_string());
    task.seal();
    let revision = task
        .new_revision(&task.title, &task.objective, now, None)
        .unwrap();
    store.create_task(&task, &revision).unwrap();
    store
        .transition_task(&id, 1, TaskState::Ready, now + 1, None)
        .unwrap();
    let attempt_id = format!("attempt:{suffix}-1");
    let mut attempt = AttemptRecord::start(&attempt_id, &id, 1, agent, now + 2).unwrap();
    attempt.seal();
    store.start_attempt(&attempt).unwrap();
    let running = store.load_task(&id).unwrap().unwrap();
    (running, attempt)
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

fn service(
    store: SqliteTaskStore,
    clock: &TestClock,
    probe: Arc<MockProbe>,
    authorizer: Arc<dyn FileWaitAuthorizer>,
    config: WaitServiceConfig,
) -> TaskWaitService {
    TaskWaitService::new(store, clock.clock())
        .with_config(config)
        .with_process_probe(probe)
        .with_file_authorizer(authorizer)
}

fn empty_authorizer() -> Arc<dyn FileWaitAuthorizer> {
    Arc::new(PathRootAuthorizer::new(Vec::new()))
}

#[test]
fn process_wait_registration_running_unchanged_and_confirmed_exit() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    let clock = TestClock::new(1_000);
    let probe = Arc::new(MockProbe::default());
    probe.set(4242, None, ProcessStatus::Running);
    let service = service(
        store.clone(),
        &clock,
        probe.clone(),
        empty_authorizer(),
        WaitServiceConfig::default(),
    );
    let (task, attempt) = running_task(&store, "compile", "agent-a", 990);
    let wait = service
        .register(
            WaitRegistration::process(
                &task.id,
                WaitKind::Compilation,
                "cargo build",
                4242,
                "cargo build",
            )
            .with_id("wait:compile")
            .with_attempt(&attempt.id)
            .with_agent("agent-a")
            .with_destination("agent-a"),
        )
        .unwrap();
    assert_eq!(wait.task_revision, 1);
    assert_eq!(wait.attempt_id.as_deref(), Some(attempt.id.as_str()));
    assert!(wait.automatic_observation);
    let waiting = store.load_task(&task.id).unwrap().unwrap();
    assert_eq!(waiting.state, TaskState::Waiting);
    assert_eq!(
        waiting.waiting_reason_code.as_deref(),
        Some("waiting_compilation")
    );
    // Registering the same active identity is idempotent.
    let duplicate = service
        .register(
            WaitRegistration::process(
                &task.id,
                WaitKind::Compilation,
                "cargo build",
                4242,
                "cargo build",
            )
            .with_id("wait:compile")
            .with_attempt(&attempt.id)
            .with_agent("agent-a")
            .with_destination("agent-a"),
        )
        .unwrap();
    assert_eq!(duplicate.id, wait.id);
    assert_eq!(store.list_waits(&task.id).unwrap().len(), 1);
    // First observation at due time records the running diagnostic once.
    clock.set(1_002);
    let first = service.tick().unwrap();
    assert_eq!(first.examined, 1);
    assert_eq!(first.updated, 1);
    assert_eq!(first.items[0].outcome, WaitServiceOutcome::Updated);
    assert_eq!(first.items[0].detail, "process_running");
    let after_first = store.load_wait("wait:compile").unwrap().unwrap();
    let revision_after_first = after_first.record_revision;
    let activity_after_first = store
        .list_activity(&crate::durable_tasks::ActivityFilter {
            task_id: Some(task.id.clone()),
            ..Default::default()
        })
        .unwrap()
        .events
        .len();
    // Unchanged observation writes no wait record and no activity entry.
    clock.set(1_004);
    let second = service.tick().unwrap();
    assert_eq!(second.unchanged, 1);
    assert_eq!(second.updated, 0);
    let after_second = store.load_wait("wait:compile").unwrap().unwrap();
    assert_eq!(after_second.record_revision, revision_after_first);
    assert_eq!(
        store
            .list_activity(&crate::durable_tasks::ActivityFilter {
                task_id: Some(task.id.clone()),
                ..Default::default()
            })
            .unwrap()
            .events
            .len(),
        activity_after_first
    );
    // Confirmed successful exit satisfies the wait exactly once and publishes one durable event.
    probe.set(4242, None, ProcessStatus::Exited { exit_code: Some(0) });
    clock.set(1_006);
    let third = service.tick().unwrap();
    assert_eq!(third.satisfied, 1);
    assert_eq!(third.items[0].outcome, WaitServiceOutcome::Satisfied);
    assert_eq!(third.items[0].detail, "compilation_process_exited_zero");
    let satisfied_event_id = third.items[0].event_id.clone().expect("event id");
    let closed = store.load_wait("wait:compile").unwrap().unwrap();
    assert_eq!(closed.state, WaitingConditionState::Satisfied);
    let event = service
        .latest_event_for_wait("wait:compile")
        .unwrap()
        .unwrap();
    assert_eq!(event.id, satisfied_event_id);
    assert_eq!(event.category, ContinuationEventCategory::WaitSatisfied);
    assert_eq!(event.task_revision, 1);
    assert_eq!(event.attempt_id.as_deref(), Some(attempt.id.as_str()));
    assert_eq!(event.recipient, "agent-a");
    assert_eq!(
        event.delivery_state,
        crate::task_events::ContinuationDeliveryState::Pending
    );
    assert!(event.required_next_action.is_some());
    let result = service
        .wait_result(&closed)
        .unwrap()
        .expect("result reference");
    assert_eq!(result.task_revision, 1);
    assert_eq!(result.attempt_id, attempt.id);
    assert_eq!(event.evidence_refs, vec![result.id.clone()]);
    let ready = store.load_task(&task.id).unwrap().unwrap();
    assert_eq!(ready.state, TaskState::Ready);
    assert_eq!(ready.current_attempt_id, None);
    assert_eq!(
        ready.required_next_action.as_deref(),
        Some("continue_after_wait_satisfied")
    );
    let attempts = store.list_attempts(&task.id).unwrap();
    assert_eq!(attempts[0].state, AttemptState::Completed);
    assert_eq!(
        attempts[0].termination_reason.as_deref(),
        Some("wait_satisfied")
    );
    // No further due work; duplicate notification still yields one event/result.
    clock.set(1_100);
    let later = service.tick().unwrap();
    assert_eq!(later.examined, 0);
    let duplicate = store
        .observe_wait(
            "wait:compile",
            Some("waiter-outcome"),
            &WaitObservation::Satisfied {
                detail: "process_exited_zero".into(),
            },
            1_101,
        )
        .unwrap();
    assert_eq!(duplicate.outcome, WaitObservationOutcome::AlreadySatisfied);
    let events = store
        .list_continuation_events(&ContinuationEventQuery {
            waiting_id: Some("wait:compile".into()),
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(events.len(), 1);
}

#[test]
fn failed_exit_requires_owner_and_does_not_complete_task() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    let clock = TestClock::new(2_000);
    let probe = Arc::new(MockProbe::default());
    probe.set(
        777,
        None,
        ProcessStatus::Exited {
            exit_code: Some(101),
        },
    );
    let service = service(
        store.clone(),
        &clock,
        probe,
        empty_authorizer(),
        WaitServiceConfig::default(),
    );
    let (task, attempt) = running_task(&store, "failed-exit", "agent-b", 1_990);
    service
        .register(
            WaitRegistration::process(&task.id, WaitKind::Tests, "cargo test", 777, "cargo test")
                .with_id("wait:failed-exit")
                .with_attempt(&attempt.id)
                .with_destination("agent-b"),
        )
        .unwrap();
    clock.set(2_002);
    let report = service.tick().unwrap();
    assert_eq!(report.failed, 1);
    assert_eq!(report.items[0].detail, "process_exited_code_101");
    let wait = store.load_wait("wait:failed-exit").unwrap().unwrap();
    assert_eq!(wait.state, WaitingConditionState::Failed);
    let task_after = store.load_task(&task.id).unwrap().unwrap();
    assert_eq!(task_after.state, TaskState::AwaitingOwner);
    assert_eq!(
        task_after.waiting_reason_code.as_deref(),
        Some("wait_failed")
    );
    assert!(task_after.latest_result.is_none());
    let event = service
        .latest_event_for_wait("wait:failed-exit")
        .unwrap()
        .unwrap();
    assert_eq!(event.category, ContinuationEventCategory::WaitFailed);
    assert_eq!(event.outcome, "failed");
    assert_eq!(
        event.required_next_action.as_deref(),
        Some("owner_review_failed_condition")
    );
    assert!(!event.requires_reconciliation);
    assert!(event.evidence_refs.is_empty());
}

#[test]
fn loss_of_process_evidence_is_unavailable_never_success() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    let clock = TestClock::new(3_000);
    let probe = Arc::new(MockProbe::default());
    probe.set(900, None, ProcessStatus::Running);
    let service = service(
        store.clone(),
        &clock,
        probe.clone(),
        empty_authorizer(),
        WaitServiceConfig::default(),
    );
    let (task_replaced, attempt_replaced) = running_task(&store, "replaced", "agent-c", 2_990);
    service
        .register(
            WaitRegistration::process(
                &task_replaced.id,
                WaitKind::ExternalProcess,
                "watcher",
                900,
                "watcher",
            )
            .with_id("wait:replaced")
            .with_attempt(&attempt_replaced.id),
        )
        .unwrap();
    clock.set(3_002);
    service.tick().unwrap();
    // PID replaced: stop observation, emit unavailable event, never fabricate completion.
    probe.set(900, None, ProcessStatus::Replaced);
    clock.set(3_004);
    let report = service.tick().unwrap();
    assert_eq!(report.observation_unavailable, 1);
    assert_eq!(report.stopped_observation, 1);
    let wait = store.load_wait("wait:replaced").unwrap().unwrap();
    assert_eq!(wait.state, WaitingConditionState::ObservationUnavailable);
    assert!(!wait.automatic_observation);
    assert_eq!(
        wait.last_observation.as_deref(),
        Some("process_identity_replaced")
    );
    let event = service
        .latest_event_for_wait("wait:replaced")
        .unwrap()
        .unwrap();
    assert_eq!(
        event.category,
        ContinuationEventCategory::WaitObservationUnavailable
    );
    assert_eq!(event.outcome, "observation_unavailable");
    assert!(event.requires_reconciliation);
    assert!(
        event
            .required_next_action
            .as_deref()
            .unwrap()
            .contains("owner_review")
    );
    assert!(
        store
            .list_continuation_events(&ContinuationEventQuery {
                waiting_id: Some("wait:replaced".into()),
                limit: 10,
                ..Default::default()
            })
            .unwrap()
            .iter()
            .all(|event| event.category != ContinuationEventCategory::WaitSatisfied)
    );
    // Stopped observation is no longer due; ticking long after writes nothing.
    clock.set(9_999);
    assert_eq!(service.tick().unwrap().examined, 0);
    // Exited without exit code (Linux reaped process) is also unavailable, not zero.
    probe.set(901, None, ProcessStatus::Exited { exit_code: None });
    clock.set(3_009);
    let (task_unknown, attempt_unknown) = running_task(&store, "no-code", "agent-c", 3_000);
    service
        .register(
            WaitRegistration::process(
                &task_unknown.id,
                WaitKind::Compilation,
                "build",
                901,
                "build",
            )
            .with_id("wait:no-code")
            .with_attempt(&attempt_unknown.id),
        )
        .unwrap();
    clock.set(3_011);
    let report = service.tick().unwrap();
    assert_eq!(report.observation_unavailable, 1);
    assert_eq!(report.items[0].detail, "process_exited_without_exit_code");
    let wait = store.load_wait("wait:no-code").unwrap().unwrap();
    assert_eq!(wait.state, WaitingConditionState::ObservationUnavailable);
    assert!(!wait.automatic_observation);
    assert!(!wait_categories_include_satisfied(&store, "wait:no-code"));
    let task_after = store.load_task(&task_unknown.id).unwrap().unwrap();
    assert_ne!(task_after.state, TaskState::Completed);
    assert!(task_after.latest_result.is_none());
}

fn wait_categories_include_satisfied(store: &SqliteTaskStore, wait_id: &str) -> bool {
    store
        .list_continuation_events(&ContinuationEventQuery {
            waiting_id: Some(wait_id.to_string()),
            limit: 10,
            ..Default::default()
        })
        .unwrap()
        .iter()
        .any(|event| event.category == ContinuationEventCategory::WaitSatisfied)
}

#[test]
fn file_wait_authorization_presence_atomic_publication_and_revocation() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    let clock = TestClock::new(4_000);
    let probe = Arc::new(MockProbe::default());
    let authorizer = Arc::new(PathRootAuthorizer::new(vec![
        workspace.path().to_path_buf(),
    ]));
    let service = service(
        store.clone(),
        &clock,
        probe.clone(),
        authorizer.clone(),
        WaitServiceConfig::default(),
    );
    // Unauthorized path registration is rejected fail-closed.
    let (other_task, _) = running_task(&store, "file-denied", "agent-d", 3_990);
    let denied_path = workspace.path().join("..").join("outside.txt");
    let denied = service.register(WaitRegistration::file(
        &other_task.id,
        "outside artifact",
        denied_path.to_string_lossy(),
    ));
    assert!(
        matches!(denied, Err(TaskError::InvalidInput(message)) if message.contains("not authorized"))
    );
    // Already present at registration is observed satisfied without waiting.
    let present = workspace.path().join("already.txt");
    std::fs::write(&present, b"done").unwrap();
    let (task_present, _) = running_task(&store, "file-present", "agent-d", 3_990);
    service
        .register(
            WaitRegistration::file(
                &task_present.id,
                "present artifact",
                present.to_string_lossy(),
            )
            .with_id("wait:file-present"),
        )
        .unwrap();
    clock.set(4_005);
    let report = service.tick().unwrap();
    assert_eq!(report.satisfied, 1);
    assert_eq!(report.items[0].detail, "file_present");
    assert_eq!(
        store.load_wait("wait:file-present").unwrap().unwrap().state,
        WaitingConditionState::Satisfied
    );
    // Created later via atomic publication.
    let target = workspace.path().join("artifact.bin");
    let (task_create, attempt_create) = running_task(&store, "file-create", "agent-d", 3_990);
    service
        .register(
            WaitRegistration::file(
                &task_create.id,
                "published artifact",
                target.to_string_lossy(),
            )
            .with_id("wait:file-create")
            .with_attempt(&attempt_create.id),
        )
        .unwrap();
    clock.set(4_010);
    let pending = service.tick().unwrap();
    assert_eq!(pending.updated, 1);
    assert_eq!(pending.items[0].detail, "file_not_present");
    clock.set(4_015);
    let unchanged = service.tick().unwrap();
    assert_eq!(unchanged.unchanged, 1);
    let temporary = workspace.path().join("artifact.tmp");
    std::fs::write(&temporary, b"artifact").unwrap();
    std::fs::rename(&temporary, &target).unwrap();
    clock.set(4_020);
    let satisfied = service.tick().unwrap();
    assert_eq!(satisfied.satisfied, 1);
    assert_eq!(satisfied.items[0].detail, "file_present");
    // Revocation while waiting stops observation and explains; no success is fabricated.
    let revoked_target = workspace.path().join("never-appears.txt");
    let (task_revoke, attempt_revoke) = running_task(&store, "file-revoke", "agent-d", 4_010);
    service
        .register(
            WaitRegistration::file(
                &task_revoke.id,
                "revoked artifact",
                revoked_target.to_string_lossy(),
            )
            .with_id("wait:file-revoke")
            .with_attempt(&attempt_revoke.id),
        )
        .unwrap();
    clock.set(4_025);
    service.tick().unwrap();
    authorizer.revoke();
    clock.set(4_030);
    let revoked = service.tick().unwrap();
    assert_eq!(revoked.observation_unavailable, 1);
    assert_eq!(revoked.stopped_observation, 1);
    let wait = store.load_wait("wait:file-revoke").unwrap().unwrap();
    assert_eq!(wait.state, WaitingConditionState::ObservationUnavailable);
    assert!(!wait.automatic_observation);
    assert_eq!(
        wait.last_observation.as_deref(),
        Some("file_observation_permission_revoked")
    );
    let event = service
        .latest_event_for_wait("wait:file-revoke")
        .unwrap()
        .unwrap();
    assert_eq!(
        event.category,
        ContinuationEventCategory::WaitObservationUnavailable
    );
    assert!(event.requires_reconciliation);
    assert_eq!(event.recipient, "agent-d");
    // The task is not completed and no result exists.
    let task_after = store.load_task(&task_revoke.id).unwrap().unwrap();
    assert_ne!(task_after.state, TaskState::Completed);
    assert!(task_after.latest_result.is_none());
    // Workspace directory disappearing yields unavailable (retryable) without revocation.
    authorizer.set_roots(vec![workspace.path().to_path_buf()]);
    let parent = workspace.path().join("sub");
    std::fs::create_dir_all(&parent).unwrap();
    let disappeared = parent.join("gone.txt");
    let (task_dir, attempt_dir) = running_task(&store, "file-dir", "agent-d", 4_020);
    service
        .register(
            WaitRegistration::file(&task_dir.id, "dir artifact", disappeared.to_string_lossy())
                .with_id("wait:file-dir")
                .with_attempt(&attempt_dir.id),
        )
        .unwrap();
    clock.set(4_035);
    service.tick().unwrap();
    std::fs::remove_dir_all(&parent).unwrap();
    clock.set(4_040);
    let dir_report = service.tick().unwrap();
    assert_eq!(dir_report.items[0].detail, "file_parent_unavailable");
    let dir_wait = store.load_wait("wait:file-dir").unwrap().unwrap();
    assert_eq!(
        dir_wait.state,
        WaitingConditionState::ObservationUnavailable
    );
    assert!(
        dir_wait.automatic_observation,
        "transient missing directory remains retryable"
    );
    // Restoring the directory and creating the file later reconsiders and satisfies once.
    std::fs::create_dir_all(&parent).unwrap();
    std::fs::write(&disappeared, b"restored").unwrap();
    clock.set(4_050);
    let recovered = service.tick().unwrap();
    assert!(recovered.satisfied >= 1);
    assert_eq!(
        store.load_wait("wait:file-dir").unwrap().unwrap().state,
        WaitingConditionState::Satisfied
    );
}

#[test]
fn scheduled_time_deadlines_clock_changes_and_delayed_observation() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    let clock = TestClock::new(5_000);
    let probe = Arc::new(MockProbe::default());
    let service = service(
        store.clone(),
        &clock,
        probe,
        empty_authorizer(),
        WaitServiceConfig::default(),
    );
    let (task1, _) = running_task(&store, "time-before", "agent-t", 4_990);
    service
        .register(
            WaitRegistration::scheduled_time(&task1.id, "scheduled before deadline", 5_100)
                .with_id("wait:time-before")
                .with_deadline(5_200),
        )
        .unwrap();
    // Not due yet and nothing observed before the scheduled time.
    assert_eq!(service.tick().unwrap().examined, 0);
    // Clock moves backwards: still pending and nothing due.
    clock.set(4_500);
    assert_eq!(service.tick().unwrap().examined, 0);
    clock.set(5_100);
    let satisfied = service.tick().unwrap();
    assert_eq!(satisfied.satisfied, 1);
    assert_eq!(
        store.load_wait("wait:time-before").unwrap().unwrap().state,
        WaitingConditionState::Satisfied
    );
    // Delayed observation after workstation suspension: scheduled before deadline still satisfied.
    let (task2, _) = running_task(&store, "time-suspended", "agent-t", 5_000);
    service
        .register(
            WaitRegistration::scheduled_time(&task2.id, "suspended scheduled", 5_500)
                .with_id("wait:time-suspended")
                .with_deadline(5_600),
        )
        .unwrap();
    clock.set(99_999);
    let delayed = service.tick().unwrap();
    assert_eq!(delayed.satisfied, 1);
    assert_eq!(delayed.items[0].detail, "scheduled_time_reached");
    // Scheduled after deadline: timeout wins and never proves completion.
    let (task3, _) = running_task(&store, "time-deadline-first", "agent-t", 5_000);
    service
        .register(
            WaitRegistration::scheduled_time(&task3.id, "deadline first", 5_800)
                .with_id("wait:time-deadline-first")
                .with_deadline(5_700),
        )
        .unwrap();
    clock.set(5_700);
    let timed_out = service.tick().unwrap();
    assert_eq!(timed_out.timed_out, 1);
    let timeout_wait = store
        .load_wait("wait:time-deadline-first")
        .unwrap()
        .unwrap();
    assert_eq!(timeout_wait.state, WaitingConditionState::TimedOut);
    assert!(service.wait_result(&timeout_wait).unwrap().is_none());
    let timeout_event = service
        .latest_event_for_wait("wait:time-deadline-first")
        .unwrap()
        .unwrap();
    assert_eq!(
        timeout_event.category,
        ContinuationEventCategory::WaitTimedOut
    );
    assert_eq!(timeout_event.recipient, "owner");
    let task3_after = store.load_task(&task3.id).unwrap().unwrap();
    assert_eq!(task3_after.state, TaskState::AwaitingOwner);
    assert!(task3_after.latest_result.is_none());
    // Identical timestamps: scheduled instant wins exactly at boundary.
    let (task4, _) = running_task(&store, "time-equal", "agent-t", 5_000);
    service
        .register(
            WaitRegistration::scheduled_time(&task4.id, "equal boundary", 6_000)
                .with_id("wait:time-equal")
                .with_deadline(6_000),
        )
        .unwrap();
    clock.set(5_999);
    assert_eq!(service.tick().unwrap().examined, 0);
    clock.set(6_000);
    let eq = service.tick().unwrap();
    assert_eq!(eq.satisfied, 1);
    // Clock moving backwards after satisfaction does not reopen the closed wait.
    clock.set(1_000);
    assert_eq!(service.tick().unwrap().examined, 0);
    assert_eq!(
        store.load_wait("wait:time-equal").unwrap().unwrap().state,
        WaitingConditionState::Satisfied
    );
}

#[test]
fn task_dependency_completion_failure_cancellation_and_wakeup() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    let clock = TestClock::new(7_000);
    let probe = Arc::new(MockProbe::default());
    let service = service(
        store.clone(),
        &clock,
        probe,
        empty_authorizer(),
        WaitServiceConfig::default(),
    );
    // Dependency completed before observer registration.
    let (done_dep, done_attempt) = running_task(&store, "dep-done", "agent-dep", 6_990);
    let done_dep = complete_with_result(&store, &done_dep.id, &done_attempt.id, "dep-done", 6_999);
    let (parent_ready, attempt_ready) = running_task(&store, "parent-ready", "agent-p", 6_990);
    let wait = service
        .register(
            WaitRegistration::task_completion(
                &parent_ready.id,
                "already completed dependency",
                done_dep.id.clone(),
            )
            .with_id("wait:dep-ready")
            .with_attempt(&attempt_ready.id),
        )
        .unwrap();
    assert_eq!(wait.kind, WaitKind::TaskCompletion);
    let first = service.tick().unwrap();
    assert_eq!(first.satisfied, 1);
    assert_eq!(first.items[0].detail, "dependency_completed");
    assert_eq!(
        store.load_wait("wait:dep-ready").unwrap().unwrap().state,
        WaitingConditionState::Satisfied
    );
    // Completion while waiting wakes the waiter immediately (due_at bumped to now).
    let (dep_running, dep_run_attempt) = running_task(&store, "dep-run", "agent-dep", 6_990);
    let (parent_waiting, attempt_waiting) = running_task(&store, "parent-run", "agent-p", 6_990);
    service
        .register(
            WaitRegistration::task_completion(
                &parent_waiting.id,
                "running dependency",
                dep_running.id.clone(),
            )
            .with_id("wait:dep-run")
            .with_attempt(&attempt_waiting.id),
        )
        .unwrap();
    let pending = service.tick().unwrap();
    assert_eq!(pending.updated, 1);
    assert_eq!(pending.items[0].detail, "dependency_pending");
    clock.set(7_000); // no clock advance
    complete_with_result(
        &store,
        &dep_running.id,
        &dep_run_attempt.id,
        "dep-run",
        7_000,
    );
    let woken = service.tick().unwrap();
    assert_eq!(
        woken.satisfied, 1,
        "terminal dependency bumped due_at to now"
    );
    assert_eq!(woken.items[0].detail, "dependency_completed");
    assert_eq!(
        store.load_task(&parent_waiting.id).unwrap().unwrap().state,
        TaskState::Ready
    );
    // Failed dependency produces a failed observation and owner attention.
    let (dep_fail, _) = running_task(&store, "dep-fail", "agent-dep", 6_990);
    let (parent_fail, attempt_fail) = running_task(&store, "parent-fail", "agent-p", 6_990);
    service
        .register(
            WaitRegistration::task_completion(
                &parent_fail.id,
                "failing dependency",
                dep_fail.id.clone(),
            )
            .with_id("wait:dep-fail")
            .with_attempt(&attempt_fail.id),
        )
        .unwrap();
    service.tick().unwrap();
    let dep_fail = store.load_task(&dep_fail.id).unwrap().unwrap();
    store
        .transition_task(
            &dep_fail.id,
            dep_fail.record_revision,
            TaskState::Failed,
            7_010,
            Some("dependency failed"),
        )
        .unwrap();
    clock.set(7_010);
    let failed = service.tick().unwrap();
    assert_eq!(failed.failed, 1);
    assert_eq!(failed.items[0].detail, "dependency_failed");
    assert_eq!(
        store.load_task(&parent_fail.id).unwrap().unwrap().state,
        TaskState::AwaitingOwner
    );
    let fail_event = service
        .latest_event_for_wait("wait:dep-fail")
        .unwrap()
        .unwrap();
    assert_eq!(fail_event.category, ContinuationEventCategory::WaitFailed);
    // Cancelled dependency is a confirmed non-success outcome, never completion.
    let (dep_cancel, _) = running_task(&store, "dep-cancel", "agent-dep", 6_990);
    let (parent_cancel, attempt_cancel) = running_task(&store, "parent-cancel", "agent-p", 6_990);
    service
        .register(
            WaitRegistration::task_completion(
                &parent_cancel.id,
                "cancelled dependency",
                dep_cancel.id.clone(),
            )
            .with_id("wait:dep-cancel")
            .with_attempt(&attempt_cancel.id),
        )
        .unwrap();
    service.tick().unwrap();
    let dep_cancel = store.load_task(&dep_cancel.id).unwrap().unwrap();
    store
        .cancel_task(
            &dep_cancel.id,
            dep_cancel.record_revision,
            7_020,
            Some("owner cancelled"),
        )
        .unwrap();
    clock.set(7_020);
    let cancelled = service.tick().unwrap();
    assert_eq!(cancelled.failed, 1);
    assert_eq!(cancelled.items[0].detail, "dependency_cancelled");
    // Interrupted dependency cannot satisfy or fail; it stays pending for reconciliation.
    let (dep_int, _) = running_task(&store, "dep-int", "agent-dep", 6_990);
    let (parent_int, attempt_int) = running_task(&store, "parent-int", "agent-p", 6_990);
    service
        .register(
            WaitRegistration::task_completion(
                &parent_int.id,
                "interrupted dependency",
                dep_int.id.clone(),
            )
            .with_id("wait:dep-int")
            .with_attempt(&attempt_int.id),
        )
        .unwrap();
    service.tick().unwrap();
    let dep_int = store.load_task(&dep_int.id).unwrap().unwrap();
    store
        .transition_task(
            &dep_int.id,
            dep_int.record_revision,
            TaskState::Interrupted,
            7_030,
            None,
        )
        .unwrap();
    clock.set(7_030);
    let interrupted = service.tick().unwrap();
    assert_eq!(interrupted.updated, 1);
    assert_eq!(
        interrupted.items[0].detail,
        "dependency_requires_reconciliation"
    );
    assert_eq!(
        store.load_wait("wait:dep-int").unwrap().unwrap().state,
        WaitingConditionState::Active
    );
    // Missing dependency fails explicitly.
    let (parent_missing, attempt_missing) =
        running_task(&store, "parent-missing", "agent-p", 6_990);
    service
        .register(
            WaitRegistration::task_completion(
                &parent_missing.id,
                "missing dependency",
                "task:does-not-exist",
            )
            .with_id("wait:dep-missing")
            .with_attempt(&attempt_missing.id),
        )
        .unwrap();
    clock.set(7_040);
    let missing = service.tick().unwrap();
    assert_eq!(missing.failed, 1);
    assert_eq!(missing.items[0].detail, "dependency_task_missing");
}

#[test]
fn circular_task_wait_dependencies_are_rejected_across_graph_shapes() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    let clock = TestClock::new(8_000);
    let probe = Arc::new(MockProbe::default());
    let service = service(
        store.clone(),
        &clock,
        probe,
        empty_authorizer(),
        WaitServiceConfig::default(),
    );
    let (task_a, _) = running_task(&store, "cycle-a", "agent-a", 7_990);
    let (task_b, _) = running_task(&store, "cycle-b", "agent-a", 7_990);
    let (task_c, _) = running_task(&store, "cycle-c", "agent-a", 7_990);
    // Self wait rejected.
    assert_eq!(
        service
            .register(WaitRegistration::task_completion(
                &task_a.id,
                "self",
                task_a.id.clone()
            ))
            .unwrap_err()
            .code(),
        "circular_relationship"
    );
    service
        .register(
            WaitRegistration::task_completion(&task_a.id, "A waits B", task_b.id.clone())
                .with_id("wait:a->b"),
        )
        .unwrap();
    // Direct cycle B waits A rejected; B remains Running and no wait record exists.
    assert_eq!(
        service
            .register(
                WaitRegistration::task_completion(&task_b.id, "B waits A", task_a.id.clone())
                    .with_id("wait:b->a")
            )
            .unwrap_err()
            .code(),
        "circular_relationship"
    );
    assert_eq!(store.list_waits(&task_b.id).unwrap().len(), 0);
    assert_eq!(
        store.load_task(&task_b.id).unwrap().unwrap().state,
        TaskState::Running
    );
    // Three-node cycle A -> B -> C -> A rejected.
    service
        .register(
            WaitRegistration::task_completion(&task_b.id, "B waits C", task_c.id.clone())
                .with_id("wait:b->c"),
        )
        .unwrap();
    assert_eq!(
        service
            .register(
                WaitRegistration::task_completion(&task_c.id, "C waits A", task_a.id.clone())
                    .with_id("wait:c->a")
            )
            .unwrap_err()
            .code(),
        "circular_relationship"
    );
    assert_eq!(store.list_waits(&task_c.id).unwrap().len(), 0);
    assert_eq!(
        store.load_task(&task_c.id).unwrap().unwrap().state,
        TaskState::Running
    );
    // A diamond (two observers watching the same dependency) is acyclic and allowed.
    let (dep, _) = running_task(&store, "cycle-dep", "agent-a", 7_990);
    let (observer_1, _) = running_task(&store, "cycle-o1", "agent-a", 7_990);
    let (observer_2, _) = running_task(&store, "cycle-o2", "agent-a", 7_990);
    service
        .register(WaitRegistration::task_completion(
            &observer_1.id,
            "watch dep",
            dep.id.clone(),
        ))
        .unwrap();
    service
        .register(WaitRegistration::task_completion(
            &observer_2.id,
            "watch dep",
            dep.id.clone(),
        ))
        .unwrap();
    assert_eq!(store.list_waits(&observer_1.id).unwrap().len(), 1);
    assert_eq!(store.list_waits(&observer_2.id).unwrap().len(), 1);
}

#[test]
fn automatic_observation_boundaries_and_owner_waits() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    let clock = TestClock::new(9_000);
    let probe = Arc::new(MockProbe::default());
    let service = service(
        store.clone(),
        &clock,
        probe,
        empty_authorizer(),
        WaitServiceConfig::default(),
    );
    // Owner approval moves the task to AwaitingOwner and is never automatically observed.
    let (owner_task, _) = running_task(&store, "owner", "agent-o", 8_990);
    let owner_wait = service
        .register(
            WaitRegistration::owner_approval(&owner_task.id, "owner approval", "approval-1")
                .with_id("wait:owner"),
        )
        .unwrap();
    assert!(!owner_wait.automatic_observation);
    assert!(owner_wait.resumption_requires_owner);
    assert_eq!(
        store.load_task(&owner_task.id).unwrap().unwrap().state,
        TaskState::AwaitingOwner
    );
    // Unsupported automatic kinds remain explicit with automatic observation off.
    for (index, kind) in [
        WaitKind::CiWorkflow,
        WaitKind::NetworkAvailability,
        WaitKind::ProviderAvailability,
        WaitKind::MemoryOrVram,
    ]
    .into_iter()
    .enumerate()
    {
        let (task, _) = running_task(&store, &format!("unsupported-{index}"), "agent-u", 8_990);
        let mut registration = WaitRegistration::new(&task.id, kind, "future condition")
            .with_id(format!("wait:unsupported-{index}"));
        registration.event_source = match kind {
            WaitKind::CiWorkflow => WaitEventSource::WorkflowRun {
                provider: "github".into(),
                run_id: "run-1".into(),
            },
            WaitKind::ProviderAvailability => WaitEventSource::Provider {
                connection_id: "conn-1".into(),
            },
            WaitKind::MemoryOrVram => WaitEventSource::Resource {
                note: "gpu memory".into(),
            },
            _ => WaitEventSource::Manual {
                instruction: "manual".into(),
            },
        };
        let wait = service.register(registration).unwrap();
        assert!(
            !wait.automatic_observation,
            "{} must not auto observe",
            kind.code()
        );
        assert_eq!(wait.next_due_at, None);
    }
    let manual = service.register(
        WaitRegistration::new(&owner_task.id, WaitKind::ManualIntervention, "manual step")
            .with_id("wait:manual"),
    );
    assert!(
        manual.is_err()
            || store.load_task(&owner_task.id).unwrap().unwrap().state == TaskState::AwaitingOwner
    );
    clock.set(99_999);
    let report = service.tick().unwrap();
    assert_eq!(
        report.examined, 0,
        "owner/manual/unsupported waits never enter the automatic due queue"
    );
    assert_eq!(
        store.load_wait("wait:owner").unwrap().unwrap().state,
        WaitingConditionState::Active
    );
}

#[test]
fn restart_reconsiders_transient_unavailable_observation_without_replay() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    let clock = TestClock::new(10_000);
    let probe = Arc::new(MockProbe::default());
    let identity = ProcessIdentity::capture(std::process::id());
    let pid = if identity.pid == 0 {
        4321
    } else {
        identity.pid
    };
    probe.set_started(pid, identity.started.as_deref());
    probe.set(pid, identity.started.as_deref(), ProcessStatus::Running);
    let service = service(
        store.clone(),
        &clock,
        probe.clone(),
        empty_authorizer(),
        WaitServiceConfig::default(),
    );
    let (task, attempt) = running_task(&store, "restart-wait", "agent-r", 9_990);
    service
        .register(
            WaitRegistration::process(
                &task.id,
                WaitKind::Compilation,
                "long compilation",
                pid,
                "cargo build",
            )
            .with_id("wait:restart")
            .with_attempt(&attempt.id)
            .with_destination("agent-r"),
        )
        .unwrap();
    // Simulate reconstruction: reconcile_startup marks the transient wait unavailable and the
    // task Interrupted; model inference is never automatically resumed.
    let reconciled = store.reconcile_startup(10_000).unwrap();
    assert_eq!(reconciled.waits_observation_unavailable, 1);
    let interrupted = store.load_task(&task.id).unwrap().unwrap();
    assert_eq!(interrupted.state, TaskState::Interrupted);
    let unavailable = store.load_wait("wait:restart").unwrap().unwrap();
    assert_eq!(
        unavailable.state,
        WaitingConditionState::ObservationUnavailable
    );
    assert!(unavailable.automatic_observation);
    // Restarted service verifies the same process identity is still running → reactivates.
    clock.set(10_010);
    let restored = service.tick().unwrap();
    assert_eq!(restored.reactivated, 1);
    assert_eq!(restored.items[0].outcome, WaitServiceOutcome::Reactivated);
    assert_eq!(restored.items[0].detail, "process_running");
    let active = store.load_wait("wait:restart").unwrap().unwrap();
    assert_eq!(active.state, WaitingConditionState::Active);
    assert!(active.automatic_observation);
    assert_eq!(
        store.load_task(&task.id).unwrap().unwrap().state,
        TaskState::Interrupted
    );
    // Real exit is then recorded once; the event requires reconciliation and the task does not
    // replay automatically.
    probe.set(
        pid,
        identity.started.as_deref(),
        ProcessStatus::Exited { exit_code: Some(0) },
    );
    clock.set(10_012);
    let done = service.tick().unwrap();
    assert_eq!(done.satisfied, 1);
    let event = service
        .latest_event_for_wait("wait:restart")
        .unwrap()
        .unwrap();
    assert_eq!(event.category, ContinuationEventCategory::WaitSatisfied);
    assert!(event.requires_reconciliation);
    assert_eq!(
        event.required_next_action.as_deref(),
        Some("reconcile_before_continuing")
    );
    let task_after = store.load_task(&task.id).unwrap().unwrap();
    assert_eq!(task_after.state, TaskState::Interrupted);
    assert!(task_after.latest_result.is_none());
    // No duplicate event on a further tick.
    clock.set(10_100);
    assert_eq!(service.tick().unwrap().examined, 0);
    assert_eq!(
        store
            .list_continuation_events(&ContinuationEventQuery {
                waiting_id: Some("wait:restart".into()),
                limit: 10,
                ..Default::default()
            })
            .unwrap()
            .len(),
        2,
        "one restart unavailable event plus one satisfied event"
    );
}

#[test]
fn batched_due_query_is_fair_beyond_one_page() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    let clock = TestClock::new(11_000);
    let probe = Arc::new(MockProbe::default());
    let config = WaitServiceConfig {
        batch_limit: 1,
        ..WaitServiceConfig::default()
    };
    let service = service(store.clone(), &clock, probe, empty_authorizer(), config);
    let mut ids = Vec::new();
    for index in 0..3 {
        let (task, attempt) = running_task(&store, &format!("fair-{index}"), "agent-f", 10_990);
        let wait = service
            .register(
                WaitRegistration::task_completion(&task.id, "dependency", "task:missing-dep")
                    .with_id(format!("wait:fair-{index}"))
                    .with_attempt(&attempt.id),
            )
            .unwrap();
        ids.push(wait.id);
    }
    // batch_limit=1: each tick handles one wait; all terminal failures happen over three ticks
    // without starving any wait behind another.
    let mut processed = std::collections::BTreeSet::new();
    for _ in 0..3 {
        let report = service.tick().unwrap();
        assert_eq!(report.examined, 1);
        processed.insert(report.items[0].wait_id.clone());
    }
    assert_eq!(processed.len(), 3);
    assert_eq!(processed.into_iter().collect::<Vec<_>>(), ids);
}

#[test]
fn owned_process_probe_preserves_exit_status_and_detects_reuse() {
    let probe = OwnedProcessProbe::new();
    let mut command = if cfg!(windows) {
        let mut command = std::process::Command::new("cmd");
        command.args(["/C", "exit 0"]);
        command
    } else {
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "exit 0"]);
        command
    };
    let identity = probe.spawn(&mut command).unwrap();
    assert!(identity.pid > 0);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let status = loop {
        let observed = probe.observe(identity.pid, identity.started.as_deref());
        if !matches!(observed, ProcessStatus::Running) {
            break observed;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "child did not exit in time"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert_eq!(status, ProcessStatus::Exited { exit_code: Some(0) });
    // A different expected identity for the same PID is reported as replaced, not success.
    assert_eq!(
        probe.observe(identity.pid, Some("other-identity")),
        ProcessStatus::Replaced
    );
    // Repeated observations keep returning the preserved exit status.
    assert_eq!(
        probe.observe(identity.pid, identity.started.as_deref()),
        ProcessStatus::Exited { exit_code: Some(0) }
    );
    // Non-zero exit status is preserved as a confirmed failure code.
    let mut failing = if cfg!(windows) {
        let mut command = std::process::Command::new("cmd");
        command.args(["/C", "exit 3"]);
        command
    } else {
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "exit 3"]);
        command
    };
    let failing_identity = probe.spawn(&mut failing).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let failing_status = loop {
        let observed = probe.observe(failing_identity.pid, failing_identity.started.as_deref());
        if !matches!(observed, ProcessStatus::Running) {
            break observed;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "failing child did not exit in time"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert_eq!(failing_status, ProcessStatus::Exited { exit_code: Some(3) });
}
