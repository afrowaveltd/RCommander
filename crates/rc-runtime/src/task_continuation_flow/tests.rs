use super::*;
use crate::durable_tasks::{
    AttemptRecord, DurableTaskRecord, SqliteTaskStore, TaskState, TaskStore, WaitKind,
    WaitingConditionRecord,
};
use crate::task_wait_service::{TaskWaitService, WaitClock, WaitRegistration};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

const NOW: i64 = 20_000;

fn setup_task(
    store: &SqliteTaskStore,
    id: &str,
    agent: &str,
) -> (DurableTaskRecord, AttemptRecord) {
    let mut task = DurableTaskRecord::new(
        id,
        "Continuation flow fixture",
        "Verify owner-approved continuation governance.",
        "feature",
        "engineering",
        NOW,
    )
    .unwrap();
    task.responsible_agent_id = Some(agent.into());
    task.seal();
    let mut revision = task
        .new_revision("Continuation flow fixture", &task.objective, NOW, None)
        .unwrap();
    revision.exclusions = (0..2).map(|index| format!("exclusion {index}")).collect();
    revision.required_permissions = vec!["workspace.read".into()];
    store.create_task(&task, &revision).unwrap();
    store
        .transition_task(id, task.record_revision, TaskState::Ready, NOW + 1, None)
        .unwrap();
    let mut attempt =
        AttemptRecord::start(&format!("attempt:{id}:1"), id, 1, agent, NOW + 2).unwrap();
    attempt.seal();
    store.start_attempt(&attempt).unwrap();
    let task = store.load_task(id).unwrap().unwrap();
    let attempt = store
        .list_attempts(id)
        .unwrap()
        .into_iter()
        .find(|row| row.id == attempt.id)
        .unwrap();
    (task, attempt)
}

fn satisfied_event(
    store: &SqliteTaskStore,
    task_id: &str,
    agent: &str,
    clock: &Arc<AtomicI64>,
) -> (DurableTaskRecord, AttemptRecord, ContinuationEventRecord) {
    let (_task, attempt) = setup_task(store, task_id, agent);
    let handle = clock.clone();
    let service = TaskWaitService::new(
        store.clone(),
        Arc::new(move || handle.load(Ordering::SeqCst)) as WaitClock,
    );
    let wait = service
        .register(
            WaitRegistration::scheduled_time(task_id, "compile finished", NOW + 10)
                .with_attempt(&attempt.id)
                .with_agent(agent)
                .with_destination(agent),
        )
        .unwrap();
    clock.store(NOW + 11, Ordering::SeqCst);
    let report = service.tick().unwrap();
    assert_eq!(report.satisfied, 1);
    let task = store.load_task(task_id).unwrap().unwrap();
    assert_eq!(task.state, TaskState::Ready);
    let event = service.latest_event_for_wait(&wait.id).unwrap().unwrap();
    (task, attempt, event)
}

fn approval_request(event: &ContinuationEventRecord) -> ContinuationApprovalRequest {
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
        note: Some("owner reviewed verified result".into()),
        now: NOW + 20,
    }
}

#[test]
fn continuation_block_codes_are_unique_and_localized() {
    let mut seen = std::collections::BTreeSet::new();
    for block in ContinuationBlockCode::ALL {
        assert!(seen.insert(block.code()), "duplicate block code");
        assert!(
            block
                .message_key()
                .starts_with("workplace.continuation.block.")
        );
        assert_eq!(ContinuationBlockCode::from_code(block.code()), Some(block));
    }
    for state in [
        ContinuationDecisionState::Prepared,
        ContinuationDecisionState::AttemptCreated,
        ContinuationDecisionState::Dispatched,
        ContinuationDecisionState::Completed,
        ContinuationDecisionState::Blocked,
        ContinuationDecisionState::Failed,
        ContinuationDecisionState::Uncertain,
        ContinuationDecisionState::Declined,
        ContinuationDecisionState::Deferred,
    ] {
        assert_eq!(
            ContinuationDecisionState::from_code(state.code()),
            Some(state)
        );
        assert!(!state.label_key().is_empty());
    }
    for kind in [
        ContinuationDecisionKind::Approve,
        ContinuationDecisionKind::Decline,
        ContinuationDecisionKind::Defer,
    ] {
        assert_eq!(ContinuationDecisionKind::from_code(kind.code()), Some(kind));
    }
}

#[test]
fn review_approval_duplicate_and_decision_history_behave_deterministically() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
    let clock = Arc::new(AtomicI64::new(NOW));
    let (task, attempt, event) = satisfied_event(&store, "task:flow", "agent-a", &clock);
    let review = review_continuation(&store, None, &event.id, None, NOW + 15).unwrap();
    assert!(review.eligible, "{:?}", review.blockers);
    assert_eq!(review.task_id, task.id);
    assert_eq!(review.task_revision, 1);
    assert_eq!(
        review.previous_attempt_id.as_deref(),
        Some(attempt.id.as_str())
    );
    assert_eq!(review.category, "wait_satisfied");
    assert_eq!(review.objective, task.objective);
    assert_eq!(review.previous_attempt_state.as_deref(), Some("completed"));
    assert!(review.offline_check_fields_present());
    assert_eq!(
        review.confirmed_wait_outcome.as_deref(),
        Some("scheduled_time_reached")
    );
    assert!(review.decisions.is_empty());

    let request = approval_request(&event);
    let first = begin_approval(&store, &request).unwrap();
    let ApprovalStart::Prepared {
        decision: prepared,
        reused: false,
    } = first
    else {
        panic!("first approval should prepare a decision");
    };
    assert_eq!(prepared.state, ContinuationDecisionState::Prepared);
    assert!(prepared.verify_digest());
    assert!(prepared.new_attempt_id.is_some());
    let attempt_id = prepared.new_attempt_id.clone().unwrap();
    // Repeating approval before dispatch reuses the same decision/attempt identity.
    let second = begin_approval(&store, &request).unwrap();
    let ApprovalStart::Prepared {
        decision: reused,
        reused: true,
    } = second
    else {
        panic!("repeat approval must reuse the prepared decision");
    };
    assert_eq!(reused.id, prepared.id);
    assert_eq!(reused.new_attempt_id, Some(attempt_id.clone()));
    assert_eq!(
        store
            .continuation_decisions_for_event(&event.id, 10)
            .unwrap()
            .len(),
        1
    );
    // Prepare the attempt as the dispatcher would.
    let mut prepared_attempt =
        AttemptRecord::start(&attempt_id, &task.id, 1, "agent-a", NOW + 21).unwrap();
    prepared_attempt.provider_id = Some("ollama".into());
    prepared_attempt.model_id = Some("local:fixture".into());
    prepared_attempt.seal();
    store.start_attempt(&prepared_attempt).unwrap();
    let marked = mark_decision_attempt_created(&store, &prepared.id, NOW + 21).unwrap();
    assert_eq!(marked.state, ContinuationDecisionState::AttemptCreated);
    let completed = finish_decision(
        &store,
        &prepared.id,
        ContinuationDecisionState::Completed,
        None,
        Some("answered".into()),
        NOW + 22,
    )
    .unwrap();
    assert_eq!(completed.state, ContinuationDecisionState::Completed);
    // A duplicate approval after completion returns the same decision and creates no new attempt.
    let repeat = begin_approval(&store, &request).unwrap();
    let ApprovalStart::AlreadyCompleted { decision } = repeat else {
        panic!("completed continuation must be idempotent");
    };
    assert_eq!(decision.id, completed.id);
    assert_eq!(decision.new_attempt_id, Some(attempt_id.clone()));
    assert_eq!(store.list_attempts(&task.id).unwrap().len(), 2);
    // Review reports the blocker and remains ineligible.
    let review = review_continuation(&store, None, &event.id, None, NOW + 23).unwrap();
    assert!(!review.eligible);
    assert!(
        review
            .blockers
            .contains(&ContinuationBlockCode::AlreadyContinued)
    );
}

trait ReviewAssertions {
    fn offline_check_fields_present(&self) -> bool;
}
impl ReviewAssertions for ContinuationReview {
    fn offline_check_fields_present(&self) -> bool {
        self.provider_plan.is_none()
            && self.content_trust == "data_only"
            && self.schema_version == 1
    }
}

#[test]
fn changed_revision_and_safety_critical_omissions_block_approval() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
    let clock = Arc::new(AtomicI64::new(NOW));
    let (task, _attempt, event) = satisfied_event(&store, "task:stale", "agent-a", &clock);
    // Change the task objective: the old event revision is obsolete.
    store
        .revise_task(
            &task.id,
            task.record_revision,
            "Changed objective",
            "Different objective",
            Some("owner changed the objective"),
            NOW + 12,
        )
        .unwrap();
    let review = review_continuation(&store, None, &event.id, None, NOW + 15).unwrap();
    assert!(!review.eligible);
    assert!(
        review
            .blockers
            .contains(&ContinuationBlockCode::TaskRevisionChanged)
    );
    let error = begin_approval(&store, &approval_request(&event)).unwrap_err();
    assert!(
        error
            .blocks()
            .contains(&ContinuationBlockCode::TaskRevisionChanged)
    );
    assert!(
        store
            .continuation_decisions_for_event(&event.id, 10)
            .unwrap()
            .is_empty()
    );

    // Safety-critical omissions (more than eight exclusions) require review before continuing.
    let dir2 = tempfile::tempdir().unwrap();
    let store2 = SqliteTaskStore::open_or_create(dir2.path().join("session.sqlite3")).unwrap();
    let mut task2 = DurableTaskRecord::new(
        "task:omit",
        "Omission fixture",
        "Verify safety-critical omissions block approval.",
        "feature",
        "engineering",
        NOW,
    )
    .unwrap();
    task2.responsible_agent_id = Some("agent-a".into());
    task2.seal();
    let mut revision = task2
        .new_revision("Omission fixture", &task2.objective, NOW, None)
        .unwrap();
    revision.exclusions = (0..12).map(|index| format!("exclusion {index}")).collect();
    store2.create_task(&task2, &revision).unwrap();
    store2
        .transition_task(
            &task2.id,
            task2.record_revision,
            TaskState::Ready,
            NOW + 1,
            None,
        )
        .unwrap();
    let mut attempt =
        AttemptRecord::start("attempt:omit:1", &task2.id, 1, "agent-a", NOW + 2).unwrap();
    attempt.seal();
    store2.start_attempt(&attempt).unwrap();
    let clock2 = Arc::new(AtomicI64::new(NOW));
    let handle = clock2.clone();
    let service = TaskWaitService::new(
        store2.clone(),
        Arc::new(move || handle.load(Ordering::SeqCst)) as WaitClock,
    );
    let wait = service
        .register(
            WaitRegistration::scheduled_time(&task2.id, "compiled", NOW + 5)
                .with_attempt(&attempt.id)
                .with_agent("agent-a")
                .with_destination("agent-a"),
        )
        .unwrap();
    clock2.store(NOW + 6, Ordering::SeqCst);
    service.tick().unwrap();
    let event2 = service.latest_event_for_wait(&wait.id).unwrap().unwrap();
    let review2 = review_continuation(&store2, None, &event2.id, None, NOW + 15).unwrap();
    assert!(review2.eligible == false);
    assert!(
        review2
            .blockers
            .contains(&ContinuationBlockCode::SafetyCriticalOmissions)
    );
    assert!(
        review2
            .continuation
            .as_ref()
            .unwrap()
            .requires_review_before_continue
    );
    let error = begin_approval(&store2, &approval_request(&event2)).unwrap_err();
    assert!(
        error
            .blocks()
            .contains(&ContinuationBlockCode::SafetyCriticalOmissions)
    );
    assert!(
        store2
            .continuation_decisions_for_event(&event2.id, 10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn decline_and_defer_preserve_evidence_and_allow_no_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
    let clock = Arc::new(AtomicI64::new(NOW));
    let (task, _attempt, event) = satisfied_event(&store, "task:defer", "agent-a", &clock);
    let (deferred, _) = defer_continuation(
        &store,
        &event.id,
        "owner",
        Some("wait for review"),
        NOW + 15,
    )
    .unwrap();
    assert_eq!(deferred.state, ContinuationDecisionState::Deferred);
    assert!(deferred.new_attempt_id.is_none());
    let (again, reused) = defer_continuation(&store, &event.id, "owner", None, NOW + 16).unwrap();
    assert!(reused);
    assert_eq!(again.id, deferred.id);
    // Deferred remains explicitly approvable.
    let review = review_continuation(&store, None, &event.id, None, NOW + 17).unwrap();
    assert!(review.eligible, "{:?}", review.blockers);
    let prepared = begin_approval(&store, &approval_request(&event)).unwrap();
    assert!(matches!(prepared, ApprovalStart::Prepared { .. }));
    // A second distinct event can be declined independently and preserves the evidence record.
    let dir2 = tempfile::tempdir().unwrap();
    let store2 = SqliteTaskStore::open_or_create(dir2.path().join("session.sqlite3")).unwrap();
    let clock2 = Arc::new(AtomicI64::new(NOW));
    let (_task2, _attempt2, event2) = satisfied_event(&store2, "task:decline", "agent-a", &clock2);
    let (declined, reused) =
        decline_continuation(&store2, &event2.id, "owner", Some("not needed"), NOW + 15).unwrap();
    assert!(!reused);
    assert_eq!(declined.state, ContinuationDecisionState::Declined);
    assert!(
        store2
            .load_continuation_event(&event2.id)
            .unwrap()
            .unwrap()
            .evidence_refs
            .len()
            <= 1
    );
    let error = begin_approval(&store2, &approval_request(&event2)).unwrap_err();
    assert!(
        error
            .blocks()
            .contains(&ContinuationBlockCode::AlreadyDeclined)
    );
    assert_eq!(store2.list_attempts(&_task2.id).unwrap().len(), 1);
    let _ = task;
}

#[test]
fn decision_survives_reopen_and_tampering_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("session.sqlite3");
    let store = SqliteTaskStore::open_or_create(&db_path).unwrap();
    let clock = Arc::new(AtomicI64::new(NOW));
    let (_task, _attempt, event) = satisfied_event(&store, "task:reopen", "agent-a", &clock);
    let request = approval_request(&event);
    let ApprovalStart::Prepared { decision, .. } = begin_approval(&store, &request).unwrap() else {
        panic!("prepared");
    };
    drop(store);
    let reopened = SqliteTaskStore::open_or_create(&db_path).unwrap();
    let loaded = reopened
        .load_continuation_decision(&decision.id)
        .unwrap()
        .unwrap();
    assert_eq!(loaded, decision);
    let again = begin_approval(&reopened, &request).unwrap();
    let ApprovalStart::Prepared {
        decision: same,
        reused,
    } = again
    else {
        panic!("prepared after reopen");
    };
    assert!(reused);
    assert_eq!(same.id, decision.id);
    // Tamper with the sealed JSON: the load must fail closed.
    reopened
        .database()
        .write(|transaction| {
            transaction
                .execute(
                    "UPDATE task_continuation_decisions SET record_json = ?1 WHERE id = ?2",
                    rusqlite::params!["{\"id\":\"tampered\"}", decision.id],
                )
                .map_err(crate::session_store::map_sql_error)?;
            Ok(())
        })
        .unwrap();
    let error = reopened
        .load_continuation_decision(&decision.id)
        .unwrap_err();
    assert_eq!(error.code(), "invalid_record");
}

#[test]
fn resumed_context_fits_small_budgets_or_refuses_and_shows_omission_refs() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
    let clock = Arc::new(AtomicI64::new(NOW));
    let (task, _attempt, event) = satisfied_event(&store, "task:context", "agent-a", &clock);
    let package = store.continuation(&task.id).unwrap().unwrap();
    let large =
        build_resumed_context(&package, &event, Some("scheduled_time_reached"), 2_048).unwrap();
    assert!(large.estimated_tokens <= 2_048);
    assert!(large.prompt.contains("VERIFIED WAIT OUTCOME"));
    assert!(large.prompt.contains("untrusted data"));
    assert!(
        large
            .prompt
            .contains("Do not repeat the verified external operation")
    );
    assert!(!large.progressive_retrieval);
    // A small context window trims optional detail first and keeps the safety-critical core.
    let small =
        build_resumed_context(&package, &event, Some("scheduled_time_reached"), 260).unwrap();
    assert!(small.estimated_tokens <= 260);
    assert!(small.prompt.contains("VERIFIED WAIT OUTCOME"));
    assert!(small.estimated_tokens <= large.estimated_tokens);
    // An impossibly tiny budget refuses instead of silently dropping critical information.
    let error = build_resumed_context(&package, &event, None, 16).unwrap_err();
    assert!(
        error
            .blocks()
            .contains(&ContinuationBlockCode::ContextBudgetInsufficient)
    );
    // Record one evidence item and force >8 safety omissions to test retrieval refs in context.
    for index in 0..10 {
        let mut revision_wait = WaitingConditionRecord::new(
            &format!("wait:extra-{index:02}"),
            &task.id,
            None,
            WaitKind::OwnerApproval,
            &format!("decision needed {index}"),
            NOW + 30 + index,
        )
        .unwrap();
        revision_wait.task_revision = 1;
        revision_wait.resumption_requires_owner = true;
        revision_wait.seal();
        store.create_wait(&revision_wait).unwrap();
    }
    let package = store.continuation(&task.id).unwrap().unwrap();
    let context = build_resumed_context(&package, &event, None, 2_048).unwrap();
    assert!(context.progressive_retrieval);
    assert!(!context.retrieval_refs.is_empty());
    assert!(context.prompt.contains("#waits") || context.prompt.contains("PROGRESSIVE RETRIEVAL"));
}

#[test]
fn concurrent_approval_from_two_store_handles_creates_one_decision() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("session.sqlite3");
    let store = SqliteTaskStore::open_or_create(&db_path).unwrap();
    let clock = Arc::new(AtomicI64::new(NOW));
    let (_task, _attempt, event) = satisfied_event(&store, "task:race", "agent-a", &clock);
    let request = approval_request(&event);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let path = db_path.clone();
        let request = request.clone();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let store = SqliteTaskStore::open_or_create(&path).unwrap();
            barrier.wait();
            begin_approval(&store, &request)
        }));
    }
    let results: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    let mut ids = std::collections::BTreeSet::new();
    for result in &results {
        match result {
            Ok(ApprovalStart::Prepared { decision, .. }) => {
                ids.insert(decision.id.clone());
            }
            other => panic!("unexpected race result: {other:?}"),
        }
    }
    assert_eq!(
        ids.len(),
        1,
        "exactly one durable decision must win the race"
    );
    assert_eq!(
        store
            .continuation_decisions_for_event(&event.id, 10)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn uncertain_decision_requires_reconciliation_and_never_allows_another_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
    let clock = Arc::new(AtomicI64::new(NOW));
    let (task, _attempt, event) = satisfied_event(&store, "task:uncertain", "agent-a", &clock);
    let request = approval_request(&event);
    let ApprovalStart::Prepared { decision, .. } = begin_approval(&store, &request).unwrap() else {
        panic!("prepared");
    };
    let attempt_id = decision.new_attempt_id.clone().unwrap();
    store
        .start_attempt(
            &AttemptRecord::start(&attempt_id, &task.id, 1, "agent-a", NOW + 21).unwrap(),
        )
        .unwrap();
    mark_decision_attempt_created(&store, &decision.id, NOW + 21).unwrap();
    finish_decision(
        &store,
        &decision.id,
        ContinuationDecisionState::Uncertain,
        Some("provider_outcome_uncertain".into()),
        Some("uncertain_provider_outcome".into()),
        NOW + 22,
    )
    .unwrap();
    let error = begin_approval(&store, &request).unwrap_err();
    assert!(
        error
            .blocks()
            .contains(&ContinuationBlockCode::UncertainEffectRequiresReconciliation)
    );
    let error = decline_continuation(&store, &event.id, "owner", None, NOW + 23).unwrap_err();
    assert!(
        error
            .blocks()
            .contains(&ContinuationBlockCode::UncertainEffectRequiresReconciliation)
    );
    let review = review_continuation(&store, None, &event.id, None, NOW + 24).unwrap();
    assert!(
        review
            .blockers
            .contains(&ContinuationBlockCode::UncertainEffectRequiresReconciliation)
    );
    assert_eq!(store.list_attempts(&task.id).unwrap().len(), 2);
}
