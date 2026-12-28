use super::*;
use crate::durable_tasks::EvidenceStore;
use crate::session_store::StorageFault;
use crate::task_continuation::{
    CONTINUATION_HARD_LIMIT_BYTES, CONTINUATION_SCHEMA_VERSION, CONTINUATION_TARGET_BYTES,
};
use crate::task_events::{
    ContinuationDeliveryState, ContinuationEventCategory, ContinuationEventQuery,
};
use rc_core::process_identity::ProcessIdentity;

fn store() -> (tempfile::TempDir, SqliteTaskStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
    (dir, store)
}

fn create(store: &SqliteTaskStore, id: &str, now: i64) -> DurableTaskRecord {
    let task = DurableTaskRecord::new(
        id,
        "Implement durable task storage",
        "Add durable task and attempt records with recovery.",
        "feature",
        "engineering",
        now,
    )
    .unwrap();
    let revision = task
        .new_revision(
            "Implement durable task storage",
            "Add durable task and attempt records with recovery.",
            now,
            None,
        )
        .unwrap();
    store.create_task(&task, &revision).unwrap();
    store.load_task(id).unwrap().unwrap()
}

fn begin(
    store: &SqliteTaskStore,
    task: &DurableTaskRecord,
    attempt_id: &str,
    now: i64,
) -> AttemptRecord {
    let attempt =
        AttemptRecord::start(attempt_id, &task.id, task.current_revision, "deepseek", now).unwrap();
    let (_, attempt) = store.start_attempt(&attempt).unwrap();
    attempt
}

fn verified_result(
    attempt_id: &str,
    revision: u32,
    id: &str,
    evidence: &[&str],
) -> ResultReference {
    ResultReference {
        id: id.to_string(),
        attempt_id: attempt_id.to_string(),
        task_revision: revision,
        summary: "tests passed".into(),
        verified: true,
        verification_code: "tests_passed".into(),
        evidence_refs: evidence.iter().map(|item| item.to_string()).collect(),
        created_at: 100,
    }
}

#[test]
fn lifecycle_rejects_invalid_transitions_and_requires_completion_evidence() {
    let (_dir, store) = store();
    let task = create(&store, "task:lifecycle", 10);
    assert_eq!(task.state, TaskState::Created);
    let error = store
        .transition_task(
            &task.id,
            task.record_revision,
            TaskState::Completed,
            11,
            None,
        )
        .unwrap_err();
    assert_eq!(
        error,
        TaskError::InvalidTransition {
            from: TaskState::Created,
            to: TaskState::Completed
        }
    );
    let ready = store
        .transition_task(&task.id, task.record_revision, TaskState::Ready, 12, None)
        .unwrap();
    assert_eq!(ready.state, TaskState::Ready);
    let attempt = begin(&store, &ready, "attempt:1", 13);
    assert_eq!(attempt.task_revision, 1);
    // Finishing an attempt (or a model response) is not task completion: the task returns to
    // Ready once the attempt ends.
    let finished = store
        .finish_attempt(
            &attempt.id,
            AttemptState::Completed,
            Some("turn_finished"),
            14,
        )
        .unwrap();
    assert_eq!(finished.state, AttemptState::Completed);
    let after = store.load_task(&task.id).unwrap().unwrap();
    assert_eq!(after.state, TaskState::Ready);
    // Even claiming completion without verified evidence is refused.
    let attempt2 = begin(&store, &after, "attempt:2", 15);
    let after_attempt2 = store.load_task(&task.id).unwrap().unwrap();
    let claimed = store
        .complete_task(
            &task.id,
            after_attempt2.record_revision,
            16,
            Some("agent_said_done"),
        )
        .unwrap_err();
    assert_eq!(claimed, TaskError::CompletionEvidenceRequired);
    // An unverified result is recorded but never promotes to completion evidence.
    let mut unverified = verified_result(&attempt2.id, 1, "result:unverified", &["evidence:1"]);
    unverified.verified = false;
    let after_unverified = store.record_result(&unverified, 17).unwrap();
    assert!(after_unverified.latest_result.is_none());
    assert_eq!(
        store
            .complete_task(&task.id, after_unverified.record_revision, 18, None)
            .unwrap_err(),
        TaskError::CompletionEvidenceRequired
    );
    // A verified result without evidence references is still insufficient.
    let no_evidence = verified_result(&attempt2.id, 1, "result:no-evidence", &[]);
    let after_no_evidence = store.record_result(&no_evidence, 19).unwrap();
    assert_eq!(
        store
            .complete_task(&task.id, after_no_evidence.record_revision, 20, None)
            .unwrap_err(),
        TaskError::CompletionEvidenceRequired
    );
    let verified = verified_result(&attempt2.id, 1, "result:verified", &["evidence:1"]);
    let after_verified = store.record_result(&verified, 21).unwrap();
    assert_eq!(
        after_verified
            .latest_result
            .as_ref()
            .map(|result| result.id.as_str()),
        Some("result:verified")
    );
    let completed = store
        .complete_task(
            &task.id,
            after_verified.record_revision,
            22,
            Some("checks passed"),
        )
        .unwrap();
    assert_eq!(completed.state, TaskState::Completed);
    assert_eq!(completed.recovery_state, TaskRecoveryState::Reconciled);
    // Terminal states never transition again.
    let error = store
        .transition_task(
            &task.id,
            completed.record_revision,
            TaskState::Ready,
            23,
            None,
        )
        .unwrap_err();
    assert!(matches!(error, TaskError::InvalidTransition { .. }));
}

#[test]
fn multiple_attempts_keep_independent_identities_and_history() {
    let (_dir, store) = store();
    let task = create(&store, "task:attempts", 10);
    let ready = store
        .transition_task(&task.id, task.record_revision, TaskState::Ready, 11, None)
        .unwrap();
    let first = begin(&store, &ready, "attempt:a", 12);
    let interrupted = store
        .finish_attempt(
            &first.id,
            AttemptState::Interrupted,
            Some("process_exit"),
            13,
        )
        .unwrap();
    assert_eq!(interrupted.state, AttemptState::Interrupted);
    assert_eq!(
        interrupted.recovery_state,
        TaskRecoveryState::ReconcileRequired
    );
    let after = store.load_task(&task.id).unwrap().unwrap();
    assert_eq!(after.state, TaskState::Interrupted);
    let reconciling = store
        .transition_task(
            &task.id,
            after.record_revision,
            TaskState::Reconciling,
            14,
            None,
        )
        .unwrap();
    let ready_again = store
        .transition_task(
            &task.id,
            reconciling.record_revision,
            TaskState::Ready,
            15,
            None,
        )
        .unwrap();
    let second = begin(&store, &ready_again, "attempt:b", 16);
    assert_ne!(first.id, second.id);
    let attempts = store.list_attempts(&task.id).unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].id, "attempt:a");
    assert_eq!(attempts[0].state, AttemptState::Interrupted);
    assert_eq!(
        attempts[0].termination_reason.as_deref(),
        Some("process_exit")
    );
    assert_eq!(attempts[1].id, "attempt:b");
    assert_eq!(attempts[1].state, AttemptState::Started);
    // Attempt identities cannot be reused.
    let duplicate = AttemptRecord::start("attempt:a", &task.id, 1, "deepseek", 17).unwrap();
    assert!(store.start_attempt(&duplicate).is_err());
}

#[test]
fn task_revision_changes_invalidate_obsolete_attempt_results() {
    let (_dir, store) = store();
    let task = create(&store, "task:revisions", 10);
    let ready = store
        .transition_task(&task.id, task.record_revision, TaskState::Ready, 11, None)
        .unwrap();
    let first = begin(&store, &ready, "attempt:v1", 12);
    let checkpoint = CheckpointReference {
        id: "checkpoint:1".into(),
        kind: "work-checkpoint".into(),
        summary: "half done".into(),
        created_at: 13,
    };
    let after_checkpoint = store
        .record_checkpoint(&task.id, &first.id, &checkpoint, 13)
        .unwrap();
    let revised = store
        .revise_task(
            &task.id,
            after_checkpoint.record_revision,
            "Implement durable task storage (revised)",
            "Updated objective after owner correction.",
            Some("owner objective correction"),
            20,
        )
        .unwrap();
    assert_eq!(revised.current_revision, 2);
    assert_eq!(revised.state, TaskState::Ready);
    assert!(revised.current_attempt_id.is_none());
    let revisions = store.list_revisions(&task.id).unwrap();
    assert_eq!(revisions.len(), 2);
    assert_eq!(
        revisions[1].change_reason.as_deref(),
        Some("owner objective correction")
    );
    // A result or checkpoint from the obsolete attempt/revision is refused.
    let obsolete_result = verified_result(&first.id, 1, "result:obsolete", &["evidence:1"]);
    assert_eq!(
        store.record_result(&obsolete_result, 21).unwrap_err(),
        TaskError::ObsoleteRevision {
            attempt_revision: 1,
            task_revision: 2
        }
    );
    assert!(matches!(
        store
            .record_checkpoint(&task.id, &first.id, &checkpoint, 22)
            .unwrap_err(),
        TaskError::ObsoleteAttempt(_)
    ));
    // The new revision accepts a new attempt and its verified result.
    let second = begin(&store, &revised, "attempt:v2", 23);
    let result = verified_result(&second.id, 2, "result:v2", &["evidence:2"]);
    let with_result = store.record_result(&result, 24).unwrap();
    let completed = store
        .complete_task(&task.id, with_result.record_revision, 25, None)
        .unwrap();
    assert_eq!(completed.state, TaskState::Completed);
    assert_eq!(completed.current_revision, 2);
    // The old attempt remains in history, unchanged.
    let attempts = store.list_attempts(&task.id).unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].task_revision, 1);
    assert_eq!(attempts[1].task_revision, 2);
}

#[test]
fn parent_child_relationships_validate_cycles_and_protect_deletion() {
    let (_dir, store) = store();
    let parent = create(&store, "task:parent", 10);
    let child = DurableTaskRecord::new(
        "task:child",
        "Review documentation",
        "Review the milestone documentation.",
        "review",
        "engineering",
        11,
    )
    .unwrap();
    let child_revision = child
        .new_revision(
            "Review documentation",
            "Review the milestone documentation.",
            11,
            None,
        )
        .unwrap();
    store
        .register_child(&parent.id, &child, &child_revision, "delegates", 12)
        .unwrap();
    let initial_child = store.load_task("task:child").unwrap().unwrap();
    assert_eq!(initial_child.parent_task_id.as_deref(), Some("task:parent"));
    let children = store.list_children("task:parent").unwrap();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].id, "task:child");
    // A grandchild can be registered under the child.
    let grandchild = DurableTaskRecord::new(
        "task:grandchild",
        "Check links",
        "Check every link in the review.",
        "review",
        "engineering",
        13,
    )
    .unwrap();
    let grandchild_revision = grandchild
        .new_revision("Check links", "Check every link in the review.", 13, None)
        .unwrap();
    store
        .register_child(
            "task:child",
            &grandchild,
            &grandchild_revision,
            "delegates",
            14,
        )
        .unwrap();
    let stored_child = store.load_task("task:child").unwrap().unwrap();
    // A cycle is refused: re-registering an ancestor as a child of its own descendant.
    let cycle_record = DurableTaskRecord::new(
        "task:parent",
        "Cycle attempt",
        "Cycle attempt objective.",
        "review",
        "engineering",
        15,
    )
    .unwrap();
    let cycle_revision = cycle_record
        .new_revision("Cycle attempt", "Cycle attempt objective.", 15, None)
        .unwrap();
    assert_eq!(
        store
            .register_child(
                "task:grandchild",
                &cycle_record,
                &cycle_revision,
                "delegates",
                16
            )
            .unwrap_err(),
        TaskError::CircularRelationship
    );
    // Self-parenting is refused.
    let self_record = DurableTaskRecord::new(
        "task:self",
        "Self",
        "Self objective.",
        "review",
        "engineering",
        17,
    )
    .unwrap();
    let self_revision = self_record
        .new_revision("Self", "Self objective.", 17, None)
        .unwrap();
    assert_eq!(
        store
            .register_child("task:self", &self_record, &self_revision, "delegates", 18)
            .unwrap_err(),
        TaskError::CircularRelationship
    );
    // A child's own completion never completes its parent.
    let child_ready = store
        .transition_task(
            "task:child",
            stored_child.record_revision,
            TaskState::Ready,
            19,
            None,
        )
        .unwrap();
    let attempt = begin(&store, &child_ready, "attempt:child", 20);
    let result = verified_result(&attempt.id, 1, "result:child", &["evidence:child"]);
    let with_result = store.record_result(&result, 21).unwrap();
    let child_completed = store
        .complete_task("task:child", with_result.record_revision, 22, None)
        .unwrap();
    assert_eq!(child_completed.state, TaskState::Completed);
    let parent_now = store.load_task("task:parent").unwrap().unwrap();
    assert_eq!(parent_now.state, TaskState::Created);
    assert!(parent_now.latest_result.is_none());
    // Deletion is protected: non-terminal, has children, or is a child task.
    assert!(matches!(
        store.delete_task("task:parent").unwrap_err(),
        TaskError::DeleteBlocked(_)
    ));
    assert!(matches!(
        store.delete_task("task:child").unwrap_err(),
        TaskError::DeleteBlocked(_)
    ));
    // A terminal leaf without relationships may be removed.
    let leaf = create(&store, "task:leaf", 23);
    let ready = store
        .transition_task(&leaf.id, leaf.record_revision, TaskState::Ready, 24, None)
        .unwrap();
    let attempt = begin(&store, &ready, "attempt:leaf", 25);
    let result = verified_result(&attempt.id, 1, "result:leaf", &["evidence:leaf"]);
    let with_result = store.record_result(&result, 26).unwrap();
    store
        .complete_task(&leaf.id, with_result.record_revision, 27, None)
        .unwrap();
    store.delete_task("task:leaf").unwrap();
    assert!(store.load_task("task:leaf").unwrap().is_none());
}

#[test]
fn proposal_links_and_attempts_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.sqlite3");
    let now = 100;
    {
        let store = SqliteTaskStore::open_or_create(&path).unwrap();
        let task = create(&store, "task:links", now);
        store
            .link_proposal("task:links", "repair:proposal~1", "prepared_by", now + 1)
            .unwrap();
        let linked = store.load_task(&task.id).unwrap().unwrap();
        let ready = store
            .transition_task(
                &task.id,
                linked.record_revision,
                TaskState::Ready,
                now + 2,
                None,
            )
            .unwrap();
        let mut attempt = AttemptRecord::start(
            "attempt:linked",
            &ready.id,
            ready.current_revision,
            "deepseek",
            now + 3,
        )
        .unwrap();
        attempt.model_id = Some("deepseek-v4".into());
        attempt.provider_id = Some("ollama-cloud".into());
        attempt.environment = Some("work-pc".into());
        attempt.seal();
        store.start_attempt(&attempt).unwrap();
    }
    let reopened = SqliteTaskStore::open_or_create(&path).unwrap();
    let task = reopened.load_task("task:links").unwrap().unwrap();
    assert!(
        task.related_proposal_ids
            .contains(&"repair:proposal~1".to_string())
    );
    let links = reopened.list_proposal_links("task:links").unwrap();
    assert_eq!(
        links,
        vec![("repair:proposal~1".to_string(), "prepared_by".to_string())]
    );
    assert_eq!(reopened.list_attempts("task:links").unwrap().len(), 1);
    // Duplicate proposal link is idempotent.
    reopened
        .link_proposal("task:links", "repair:proposal~1", "prepared_by", now + 4)
        .unwrap();
    assert_eq!(reopened.list_proposal_links("task:links").unwrap().len(), 1);
}

#[test]
fn waiting_conditions_are_idempotent_and_timeout_is_not_completion() {
    let (_dir, store) = store();
    let task = create(&store, "task:waits", 10);
    let ready = store
        .transition_task(&task.id, task.record_revision, TaskState::Ready, 11, None)
        .unwrap();
    let attempt = begin(&store, &ready, "attempt:waits", 12);
    let running = store.load_task(&task.id).unwrap().unwrap();
    let waiting = store
        .transition_task(
            &task.id,
            running.record_revision,
            TaskState::Waiting,
            13,
            Some("awaiting owner"),
        )
        .unwrap();
    assert_eq!(waiting.state, TaskState::Waiting);
    let mut wait = WaitingConditionRecord::new(
        "wait:owner",
        &task.id,
        Some(&attempt.id),
        WaitKind::OwnerApproval,
        "Owner decision about the label wording",
        13,
    )
    .unwrap();
    wait.resumption_requires_owner = true;
    wait.result_destination = Some("owner-decision".into());
    wait.seal();
    store.create_wait(&wait).unwrap();

    // Unchanged observation performs no write and consumes no inference.
    let first = store
        .observe_wait(
            "wait:owner",
            None,
            &WaitObservation::Pending {
                detail: "still_waiting".into(),
            },
            14,
        )
        .unwrap();
    assert_eq!(first.outcome, WaitObservationOutcome::Updated);
    let revision_after_first = first.condition.record_revision;
    let second = store
        .observe_wait(
            "wait:owner",
            None,
            &WaitObservation::Pending {
                detail: "still_waiting".into(),
            },
            15,
        )
        .unwrap();
    assert_eq!(second.outcome, WaitObservationOutcome::Unchanged);
    assert_eq!(second.condition.record_revision, revision_after_first);
    assert_eq!(second.condition.last_observed_at, Some(14));

    // Duplicate completion notifications are idempotent.
    let satisfied = store
        .observe_wait(
            "wait:owner",
            Some("decision-1"),
            &WaitObservation::Satisfied {
                detail: "owner chose Task".into(),
            },
            16,
        )
        .unwrap();
    assert_eq!(satisfied.outcome, WaitObservationOutcome::Satisfied);
    let result_id = satisfied.result.as_ref().unwrap().id.clone();
    let duplicate = store
        .observe_wait(
            "wait:owner",
            Some("decision-1"),
            &WaitObservation::Satisfied {
                detail: "owner chose Task".into(),
            },
            17,
        )
        .unwrap();
    assert_eq!(duplicate.outcome, WaitObservationOutcome::AlreadySatisfied);
    assert_eq!(duplicate.result.as_ref().unwrap().id, result_id);
    let late = store
        .observe_wait(
            "wait:owner",
            Some("decision-2"),
            &WaitObservation::Satisfied {
                detail: "duplicate event".into(),
            },
            18,
        )
        .unwrap();
    assert_eq!(late.outcome, WaitObservationOutcome::AlreadyClosed);
    let after = store.load_task(&task.id).unwrap().unwrap();
    assert_eq!(
        after.state,
        TaskState::Ready,
        "all waits finished returns to Ready"
    );
    assert!(after.waiting_reason_code.is_none());
    // Satisfying a wait never starts new work: the existing attempt history is unchanged.
    assert_eq!(store.list_attempts(&task.id).unwrap().len(), 1);

    // Timeout: recorded as timed out, surfaced to the owner, never as completion.
    let task2 = create(&store, "task:timeout", 20);
    let ready2 = store
        .transition_task(&task2.id, task2.record_revision, TaskState::Ready, 21, None)
        .unwrap();
    store
        .transition_task(
            &task2.id,
            ready2.record_revision,
            TaskState::Waiting,
            22,
            None,
        )
        .unwrap();
    let deadline_wait = WaitingConditionRecord::new(
        "wait:timeout",
        &task2.id,
        None,
        WaitKind::ScheduledTime,
        "Scheduled follow-up check",
        22,
    )
    .unwrap();
    let mut deadline_wait = deadline_wait;
    deadline_wait.deadline_at = Some(100);
    deadline_wait.seal();
    store.create_wait(&deadline_wait).unwrap();
    let timed_out = store
        .observe_wait("wait:timeout", None, &WaitObservation::TimedOut, 101)
        .unwrap();
    assert_eq!(timed_out.outcome, WaitObservationOutcome::TimedOut);
    assert_eq!(timed_out.condition.state, WaitingConditionState::TimedOut);
    let after_timeout = store.load_task(&task2.id).unwrap().unwrap();
    assert_eq!(after_timeout.state, TaskState::AwaitingOwner);
    assert_eq!(
        after_timeout.waiting_reason_code.as_deref(),
        Some("wait_timed_out")
    );
    assert!(after_timeout.latest_result.is_none());
    assert_eq!(
        evaluate_time_observation(101, Some(100), None),
        WaitObservation::TimedOut
    );
    assert_eq!(
        evaluate_time_observation(100, None, Some(100)),
        WaitObservation::Satisfied {
            detail: "scheduled_time_reached".into()
        }
    );
}

#[test]
fn process_observation_is_deterministic_and_never_infers_exit_from_denial() {
    use rc_core::process_identity::ProcessStatus;
    assert_eq!(
        evaluate_process_observation(WaitKind::Compilation, &ProcessStatus::Running),
        WaitObservation::Pending {
            detail: "process_running".into()
        }
    );
    assert_eq!(
        evaluate_process_observation(
            WaitKind::Compilation,
            &ProcessStatus::Exited { exit_code: Some(0) }
        ),
        WaitObservation::Satisfied {
            detail: "compilation_process_exited_zero".into()
        }
    );
    assert_eq!(
        evaluate_process_observation(
            WaitKind::Tests,
            &ProcessStatus::Exited {
                exit_code: Some(101)
            }
        ),
        WaitObservation::Failed {
            detail: "process_exited_code_101".into()
        }
    );
    assert_eq!(
        evaluate_process_observation(WaitKind::Tests, &ProcessStatus::AccessDenied),
        WaitObservation::Unavailable {
            detail: "process_observation_access_denied".into()
        }
    );
    assert_eq!(
        evaluate_process_observation(WaitKind::Tests, &ProcessStatus::Unknown),
        WaitObservation::Unavailable {
            detail: "process_observation_unknown".into()
        }
    );
}

#[test]
fn cancellation_scopes_are_distinct_and_never_terminate_an_external_process() {
    let (_dir, store) = store();
    let task = create(&store, "task:cancel", 10);
    let ready = store
        .transition_task(&task.id, task.record_revision, TaskState::Ready, 11, None)
        .unwrap();
    store
        .transition_task(
            &task.id,
            ready.record_revision,
            TaskState::Waiting,
            12,
            None,
        )
        .unwrap();
    let mut wait = WaitingConditionRecord::new(
        "wait:process",
        &task.id,
        None,
        WaitKind::ExternalProcess,
        "Background build process",
        12,
    )
    .unwrap();
    wait.event_source = WaitEventSource::Process {
        pid: 4_242,
        started: Some("fixture".into()),
        label: "cargo build".into(),
    };
    wait.automatic_observation = true;
    wait.seal();
    store.create_wait(&wait).unwrap();
    assert!(!wait.cancellation.can_terminate_external_operation);
    assert!(wait.cancellation.can_stop_observation);
    assert!(wait.cancellation.can_cancel_task);
    // 1. Stopping observation leaves the task and the wait active.
    let stopped = store.stop_wait_observation("wait:process", 13).unwrap();
    assert!(!stopped.automatic_observation);
    assert_eq!(stopped.state, WaitingConditionState::Active);
    assert_eq!(
        stopped.last_observation.as_deref(),
        Some("observation_stopped_by_owner")
    );
    let still_waiting = store.load_task(&task.id).unwrap().unwrap();
    assert_eq!(still_waiting.state, TaskState::Waiting);
    // 2. Cancelling the owning task cancels the wait but states the external operation was not
    //    terminated.
    let cancelled = store
        .cancel_task(
            &task.id,
            still_waiting.record_revision,
            14,
            Some("owner cancelled"),
        )
        .unwrap();
    assert_eq!(cancelled.state, TaskState::Cancelled);
    let closed = store.load_wait("wait:process").unwrap().unwrap();
    assert_eq!(closed.state, WaitingConditionState::Cancelled);
    let activity = store
        .list_activity(&ActivityFilter {
            task_id: Some(task.id.clone()),
            ..Default::default()
        })
        .unwrap();
    let cancel_event = activity
        .events
        .iter()
        .find(|event| event.kind == "wait_cancelled_with_task")
        .unwrap();
    assert_eq!(cancel_event.detail, "external_operation_not_terminated");
}

#[test]
fn process_wait_fixture_child() {
    let Ok(marker) = std::env::var("RC_WAIT_FIXTURE_MARKER") else {
        return;
    };
    let marker = std::path::PathBuf::from(marker);
    while !marker.is_file() {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

#[test]
fn real_process_wait_observation_uses_process_identity_without_inference() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("release");
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("durable_tasks::tests::process_wait_fixture_child")
        .arg("--nocapture")
        .env("RC_WAIT_FIXTURE_MARKER", &marker)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let identity = ProcessIdentity::capture(child.id());
    let (_dir, store) = store();
    let task = create(&store, "task:process", 10);
    let ready = store
        .transition_task(&task.id, task.record_revision, TaskState::Ready, 11, None)
        .unwrap();
    store
        .transition_task(
            &task.id,
            ready.record_revision,
            TaskState::Waiting,
            12,
            None,
        )
        .unwrap();
    let mut wait = WaitingConditionRecord::new(
        "wait:real-process",
        &task.id,
        None,
        WaitKind::ExternalProcess,
        "Fixture child process",
        12,
    )
    .unwrap();
    wait.event_source = WaitEventSource::Process {
        pid: identity.pid,
        started: identity.started.clone(),
        label: "fixture process".into(),
    };
    wait.automatic_observation = true;
    wait.seal();
    store.create_wait(&wait).unwrap();
    // While the child blocks on the marker file it is confirmed running.
    let running = evaluate_process_observation(WaitKind::ExternalProcess, &identity.status());
    assert_eq!(
        running,
        WaitObservation::Pending {
            detail: "process_running".into()
        }
    );
    let pending = store
        .observe_wait("wait:real-process", None, &running, 13)
        .unwrap();
    assert_eq!(pending.outcome, WaitObservationOutcome::Updated);
    // Release the process and wait for its exit to become observable. On Linux the exit code is
    // read from the zombie's /proc entry, so reap the child only after the observation; on
    // Windows the process object keeps the exit code after it ends.
    std::fs::write(&marker, b"go").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let exited = loop {
        let observation =
            evaluate_process_observation(WaitKind::ExternalProcess, &identity.status());
        if observation
            != (WaitObservation::Pending {
                detail: "process_running".into(),
            })
        {
            break observation;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "fixture child did not exit within the bounded wait"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    assert!(child.wait().unwrap().success());
    assert_eq!(
        exited,
        WaitObservation::Satisfied {
            detail: "process_exited_zero".into()
        }
    );
    let satisfied = store
        .observe_wait("wait:real-process", Some("process-exit"), &exited, 14)
        .unwrap();
    assert_eq!(satisfied.outcome, WaitObservationOutcome::Satisfied);
    let task_now = store.load_task(&task.id).unwrap().unwrap();
    assert_eq!(task_now.state, TaskState::Ready);
    // The observation loop polls while the child is a zombie on Linux (exit code readable from
    // /proc field 52) and an exited process on Windows; both expose the confirmed zero status.
    // RC-owned children use OwnedProcessProbe when the exit code must survive reaping across
    // platforms.
}

#[test]
fn restart_reconciliation_marks_transient_work_interrupted_without_replay() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.sqlite3");
    {
        let store = SqliteTaskStore::open_or_create(&path).unwrap();
        // A running task with an active attempt.
        let running = create(&store, "task:running", 10);
        let ready = store
            .transition_task(
                &running.id,
                running.record_revision,
                TaskState::Ready,
                11,
                None,
            )
            .unwrap();
        let attempt = begin(&store, &ready, "attempt:running", 12);
        let _ = attempt;
        // A waiting task whose wait depends on a transient process observation.
        let transient = create(&store, "task:transient", 20);
        let ready2 = store
            .transition_task(
                &transient.id,
                transient.record_revision,
                TaskState::Ready,
                21,
                None,
            )
            .unwrap();
        store
            .transition_task(
                &transient.id,
                ready2.record_revision,
                TaskState::Waiting,
                22,
                None,
            )
            .unwrap();
        let mut proc_wait = WaitingConditionRecord::new(
            "wait:transient",
            &transient.id,
            None,
            WaitKind::Compilation,
            "cargo build",
            22,
        )
        .unwrap();
        proc_wait.automatic_observation = true;
        proc_wait.seal();
        store.create_wait(&proc_wait).unwrap();
        // A waiting task whose wait is a durable owner decision.
        let owner = create(&store, "task:owner", 30);
        let ready3 = store
            .transition_task(&owner.id, owner.record_revision, TaskState::Ready, 31, None)
            .unwrap();
        store
            .transition_task(
                &owner.id,
                ready3.record_revision,
                TaskState::Waiting,
                32,
                None,
            )
            .unwrap();
        let mut owner_wait = WaitingConditionRecord::new(
            "wait:owner",
            &owner.id,
            None,
            WaitKind::OwnerApproval,
            "Owner approval for wording",
            32,
        )
        .unwrap();
        owner_wait.resumption_requires_owner = true;
        owner_wait.seal();
        store.create_wait(&owner_wait).unwrap();
    }
    let reopened = SqliteTaskStore::open_or_create(&path).unwrap();
    let report = reopened.reconcile_startup(500).unwrap();
    assert_eq!(report.tasks_interrupted, 1);
    assert_eq!(report.attempts_interrupted, 1);
    assert_eq!(report.waits_observation_unavailable, 1);
    assert_eq!(report.tasks_marked_interrupted_for_waits, 1);
    let running = reopened.load_task("task:running").unwrap().unwrap();
    assert_eq!(running.state, TaskState::Interrupted);
    assert_eq!(running.recovery_state, TaskRecoveryState::ReconcileRequired);
    let attempts = reopened.list_attempts("task:running").unwrap();
    assert_eq!(attempts[0].state, AttemptState::Interrupted);
    assert_eq!(
        attempts[0].termination_reason.as_deref(),
        Some("application_restarted")
    );
    let transient = reopened.load_task("task:transient").unwrap().unwrap();
    assert_eq!(transient.state, TaskState::Interrupted);
    let transient_wait = reopened.load_wait("wait:transient").unwrap().unwrap();
    assert_eq!(
        transient_wait.state,
        WaitingConditionState::ObservationUnavailable
    );
    assert_eq!(
        transient_wait.last_observation.as_deref(),
        Some("observation_unavailable_after_restart")
    );
    let owner = reopened.load_task("task:owner").unwrap().unwrap();
    assert_eq!(
        owner.state,
        TaskState::Waiting,
        "owner decision wait survives restart"
    );
    let owner_wait = reopened.load_wait("wait:owner").unwrap().unwrap();
    assert_eq!(owner_wait.state, WaitingConditionState::Active);
    // Reconciliation never starts new attempts or completes work.
    assert!(reopened.list_attempts("task:transient").unwrap().is_empty());
    assert_eq!(reopened.list_attempts("task:running").unwrap().len(), 1);
    // A second reconciliation pass changes nothing.
    let again = reopened.reconcile_startup(600).unwrap();
    assert_eq!(again.tasks_interrupted, 0);
}

#[test]
fn large_evidence_is_stored_by_reference_and_retrieved_in_bounded_fashion() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
    let task = create(&store, "task:evidence", 10);
    let evidence_store = EvidenceStore::new(dir.path().join("evidence"));
    let content = vec![b'L'; 64 * 1024];
    let reference = evidence_store
        .record(
            &store,
            &task.id,
            None,
            "compiler_output",
            "Compilation failed with 3 errors",
            Some("Full compiler output; read by reference."),
            &content,
            20,
        )
        .unwrap();
    assert_eq!(reference.size_bytes, Some(64 * 1024));
    assert!(reference.digest.is_some());
    let loaded = store.load_evidence(&reference.id).unwrap().unwrap();
    assert_eq!(loaded.size_bytes, Some(64 * 1024));
    // Small metadata row; content lives outside the database.
    let db_meta = serde_json::to_string(&loaded).unwrap();
    assert!(
        db_meta.len() < 1024,
        "metadata only: {} bytes",
        db_meta.len()
    );
    // Bounded retrieval returns the exact content and refuses oversized requests.
    let bytes = evidence_store.read_bounded(&loaded, 64 * 1024).unwrap();
    assert_eq!(bytes, content);
    assert_eq!(
        evidence_store.read_bounded(&loaded, 1024).unwrap_err(),
        TaskError::EvidenceLimitExceeded { limit: 1024 }
    );
    // A tampered file is detected by digest verification.
    let path = evidence_store
        .root()
        .join(loaded.location_ref.as_ref().unwrap());
    std::fs::write(&path, vec![b'X'; 64 * 1024]).unwrap();
    assert!(matches!(
        evidence_store.read_bounded(&loaded, 64 * 1024).unwrap_err(),
        TaskError::EvidenceIntegrity(_)
    ));
}

#[test]
fn continuation_package_is_compact_versioned_and_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.sqlite3");
    let now = 1_000;
    let (task_id, package_size, evidence_id) = {
        let store = SqliteTaskStore::open_or_create(&path).unwrap();
        let mut task = DurableTaskRecord::new(
            "task:continuation",
            "Implement durable task storage",
            "Add durable task and attempt records, structured continuation and recovery to the shared session store.",
            "feature",
            "engineering",
            now,
        )
        .unwrap();
        task.responsible_agent_id = Some("deepseek".into());
        task.workspace_ref = Some("E:/Programming/RCommander".into());
        task.seal();
        let revision = TaskRevisionRecord {
            task_id: task.id.clone(),
            revision: 1,
            title: task.title.clone(),
            objective: task.objective.clone(),
            scope: "Storage, lifecycle and Workplace read model only".into(),
            exclusions: vec![
                "No autonomous execution of recovered work".into(),
                "No cross-agent delegation".into(),
            ],
            acceptance_criteria: vec![
                "Task lifecycle transitions are validated".into(),
                "Continuation package survives restart".into(),
                "Waiting state never auto-executes".into(),
            ],
            required_permissions: vec!["provider.repair.propose".into()],
            repository_revision: Some("883916f7a59f".into()),
            created_at: now,
            accepted: true,
            change_reason: None,
        };
        store.create_task(&task, &revision).unwrap();
        let ready = store
            .transition_task(
                &task.id,
                task.record_revision,
                TaskState::Ready,
                now + 1,
                None,
            )
            .unwrap();
        let mut attempt =
            AttemptRecord::start("attempt:cont", &ready.id, 1, "deepseek", now + 2).unwrap();
        attempt.model_id = Some("deepseek-v4.1-flash".into());
        attempt.provider_id = Some("ollama-cloud".into());
        attempt.environment = Some("work-pc".into());
        attempt.seal();
        let (_, attempt) = store.start_attempt(&attempt).unwrap();
        // Checkpoint recorded through the public API.
        let checkpoint = CheckpointReference {
            id: "checkpoint:cont".into(),
            kind: "work-checkpoint".into(),
            summary: "storage schema and lifecycle tests pass".into(),
            created_at: now + 3,
        };
        store
            .record_checkpoint(&ready.id, &attempt.id, &checkpoint, now + 3)
            .unwrap();
        let evidence_store = EvidenceStore::new(dir.path().join("evidence"));
        let reference = evidence_store
            .record(
                &store,
                &ready.id,
                Some(&attempt.id),
                "test_output",
                "cargo test durable_tasks",
                Some("All durable task tests passed."),
                &vec![b'T'; 32 * 1024],
                now + 4,
            )
            .unwrap();
        let package = store.continuation(&ready.id).unwrap().unwrap();
        assert_eq!(package.schema_version, CONTINUATION_SCHEMA_VERSION);
        assert_eq!(package.task_id, "task:continuation");
        assert_eq!(package.latest_revision, 1);
        assert_eq!(
            package.current_scope,
            "Storage, lifecycle and Workplace read model only"
        );
        assert_eq!(package.exclusions.len(), 2);
        assert_eq!(package.remaining_work.len(), 3);
        assert_eq!(
            package.required_permissions,
            vec!["provider.repair.propose".to_string()]
        );
        assert_eq!(package.repository_revision.as_deref(), Some("883916f7a59f"));
        assert_eq!(
            package.last_verified_step.as_deref(),
            Some("storage schema and lifecycle tests pass")
        );
        assert!(package.evidence_refs.contains(&reference.id));
        let json = package.to_json().unwrap();
        let size = package.serialized_size_bytes();
        assert_eq!(size, json.len());
        assert!(
            size < CONTINUATION_TARGET_BYTES,
            "representative package should stay within the 1-4 KiB target: {size} bytes"
        );
        eprintln!("representative continuation package measured at {size} bytes");
        (ready.id, size, reference.id)
    };
    let reopened = SqliteTaskStore::open_or_create(&path).unwrap();
    let package = reopened.continuation(&task_id).unwrap().unwrap();
    assert_eq!(package.serialized_size_bytes(), package_size);
    assert!(package.evidence_refs.contains(&evidence_id));
    // Unknown task yields None rather than an invented package.
    assert!(reopened.continuation("task:missing").unwrap().is_none());
}

#[test]
fn secret_material_and_invalid_input_are_refused_and_storage_faults_roll_back() {
    let (_dir, store) = store();
    let secret = "sk-supersecret1234567890";
    assert!(matches!(
        DurableTaskRecord::new(
            "task:secret",
            "Fix endpoint",
            &format!("Use https://user:{secret}@example.invalid/v1"),
            "feature",
            "engineering",
            10,
        ),
        Err(TaskError::InvalidInput(_))
    ));
    let task = create(&store, "task:fault", 10);
    store.inject_fault_once(StorageFault::DiskFullOnCommit);
    let other = DurableTaskRecord::new(
        "task:fault2",
        "Faulted task",
        "Should roll back on commit failure.",
        "feature",
        "engineering",
        11,
    )
    .unwrap();
    let revision = other
        .new_revision(
            "Faulted task",
            "Should roll back on commit failure.",
            11,
            None,
        )
        .unwrap();
    let error = store.create_task(&other, &revision).unwrap_err();
    assert!(matches!(
        error,
        TaskError::Storage(StorageError::DiskFull(_))
    ));
    assert!(store.load_task("task:fault2").unwrap().is_none());
    assert!(store.list_revisions("task:fault2").unwrap().is_empty());
    // A secret in a status detail is refused too.
    let event = TaskActivityEvent::new(
        12,
        Some(&task.id),
        None,
        None,
        "status",
        false,
        "workplace.activity.waiting",
        &format!("https://example.invalid/v1?token={secret}"),
    );
    assert!(matches!(event, Err(TaskError::InvalidInput(_))));
}

fn bound_wait(
    store: &SqliteTaskStore,
    id: &str,
    task_id: &str,
    attempt_id: Option<&str>,
    task_revision: u32,
    kind: WaitKind,
    awaited: &str,
    now: i64,
) -> WaitingConditionRecord {
    let mut wait =
        WaitingConditionRecord::new(id, task_id, attempt_id, kind, awaited, now).unwrap();
    wait.task_revision = task_revision;
    wait.attribution_for_test();
    wait.seal();
    store.create_wait(&wait).unwrap();
    wait
}

trait WaitTestAttribution {
    fn attribution_for_test(&mut self);
}

impl WaitTestAttribution for WaitingConditionRecord {
    fn attribution_for_test(&mut self) {
        if let Some(attempt) = &self.attempt_id {
            self.attempt_agent_id = Some(format!("agent-of-{attempt}"));
        }
        self.result_destination = Some("agent-a".into());
    }
}

#[test]
fn late_pending_observation_cannot_modify_closed_wait_or_diagnostic() {
    let (_dir, store) = store();
    let task = create(&store, "task:late-pending", 10);
    let ready = store
        .transition_task(&task.id, task.record_revision, TaskState::Ready, 11, None)
        .unwrap();
    let attempt = begin(&store, &ready, "attempt:late", 12);
    let running = store.load_task(&task.id).unwrap().unwrap();
    store
        .transition_task(
            &task.id,
            running.record_revision,
            TaskState::Waiting,
            13,
            None,
        )
        .unwrap();
    bound_wait(
        &store,
        "wait:late-pending",
        &task.id,
        Some(&attempt.id),
        1,
        WaitKind::Compilation,
        "cargo build",
        13,
    );
    let satisfied = store
        .observe_wait(
            "wait:late-pending",
            Some("done"),
            &WaitObservation::Satisfied {
                detail: "compilation_process_exited_zero".into(),
            },
            14,
        )
        .unwrap();
    assert_eq!(satisfied.outcome, WaitObservationOutcome::Satisfied);
    let closed = store.load_wait("wait:late-pending").unwrap().unwrap();
    assert_eq!(closed.state, WaitingConditionState::Satisfied);
    let closed_revision = closed.record_revision;
    let closed_observed = closed.last_observed_at;
    let closed_detail = closed.last_observation.clone();
    let activity_before = store
        .list_activity(&ActivityFilter {
            task_id: Some(task.id.clone()),
            ..Default::default()
        })
        .unwrap()
        .events
        .len();
    // Late pending observations from a stale observer never rewrite the closed record.
    for late in 0..3 {
        let outcome = store
            .observe_wait(
                "wait:late-pending",
                None,
                &WaitObservation::Pending {
                    detail: format!("stale pending {late}"),
                },
                20 + late,
            )
            .unwrap();
        assert_eq!(outcome.outcome, WaitObservationOutcome::AlreadyClosed);
        let after = store.load_wait("wait:late-pending").unwrap().unwrap();
        assert_eq!(after.state, WaitingConditionState::Satisfied);
        assert_eq!(after.record_revision, closed_revision);
        assert_eq!(after.last_observed_at, closed_observed);
        assert_eq!(after.last_observation, closed_detail);
    }
    assert_eq!(
        store
            .list_activity(&ActivityFilter {
                task_id: Some(task.id.clone()),
                ..Default::default()
            })
            .unwrap()
            .events
            .len(),
        activity_before,
        "late pending observations write no activity"
    );
    // Deterministic barriers: pending and satisfied observations racing on independent active
    // waits are serialized by the database; the final state is always the closed satisfaction.
    for round in 0..5i64 {
        let task_id = format!("task:race-pending-{round}");
        let wait_id = format!("wait:race-pending-{round}");
        let task_round = create(&store, &task_id, 30 + round);
        let ready_round = store
            .transition_task(
                &task_id,
                task_round.record_revision,
                TaskState::Ready,
                31 + round,
                None,
            )
            .unwrap();
        let attempt_round = begin(
            &store,
            &ready_round,
            &format!("attempt:race-{round}"),
            32 + round,
        );
        let running_round = store.load_task(&task_id).unwrap().unwrap();
        store
            .transition_task(
                &task_id,
                running_round.record_revision,
                TaskState::Waiting,
                33 + round,
                None,
            )
            .unwrap();
        let mut wait = WaitingConditionRecord::new(
            &wait_id,
            &task_id,
            Some(&attempt_round.id),
            WaitKind::Tests,
            "cargo test",
            33 + round,
        )
        .unwrap();
        wait.task_revision = 1;
        wait.attempt_agent_id = Some("agent-race".into());
        wait.result_destination = Some("agent-a".into());
        wait.seal();
        store.create_wait(&wait).unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let pending_store = store.clone();
        let satisfy_store = store.clone();
        let pending_barrier = barrier.clone();
        let satisfy_barrier = barrier.clone();
        let pending_wait = wait_id.clone();
        let satisfy_wait = wait_id.clone();
        let pending = std::thread::spawn(move || {
            pending_barrier.wait();
            pending_store
                .observe_wait(
                    &pending_wait,
                    None,
                    &WaitObservation::Pending {
                        detail: "race pending".into(),
                    },
                    100 + round,
                )
                .unwrap()
                .outcome
        });
        let satisfied = std::thread::spawn(move || {
            satisfy_barrier.wait();
            satisfy_store
                .observe_wait(
                    &satisfy_wait,
                    Some("race-satisfied"),
                    &WaitObservation::Satisfied {
                        detail: "test_process_exited_zero".into(),
                    },
                    100 + round,
                )
                .unwrap()
                .outcome
        });
        let pending_outcome = pending.join().unwrap();
        let satisfied_outcome = satisfied.join().unwrap();
        assert!(
            matches!(
                pending_outcome,
                WaitObservationOutcome::Updated | WaitObservationOutcome::AlreadyClosed
            ),
            "{round}: {pending_outcome:?}"
        );
        assert!(
            matches!(
                satisfied_outcome,
                WaitObservationOutcome::Satisfied | WaitObservationOutcome::AlreadySatisfied
            ),
            "{round}: {satisfied_outcome:?}"
        );
        let final_wait = store.load_wait(&wait_id).unwrap().unwrap();
        assert_eq!(final_wait.state, WaitingConditionState::Satisfied);
        assert_eq!(
            final_wait.last_observation.as_deref(),
            Some("test_process_exited_zero")
        );
        let events = store
            .list_continuation_events(&ContinuationEventQuery {
                waiting_id: Some(wait_id.clone()),
                limit: 5,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(events.len(), 1, "one durable event per closed wait");
        assert_eq!(events[0].category, ContinuationEventCategory::WaitSatisfied);
    }
}

#[test]
fn wait_results_bind_to_task_revision_and_fence_obsolete_attempts() {
    let (_dir, store) = store();
    let task = create(&store, "task:binding", 10);
    let ready = store
        .transition_task(&task.id, task.record_revision, TaskState::Ready, 11, None)
        .unwrap();
    let attempt1 = begin(&store, &ready, "attempt:binding-1", 12);
    let running = store.load_task(&task.id).unwrap().unwrap();
    store
        .transition_task(
            &task.id,
            running.record_revision,
            TaskState::Waiting,
            13,
            None,
        )
        .unwrap();
    bound_wait(
        &store,
        "wait:binding-1",
        &task.id,
        Some(&attempt1.id),
        1,
        WaitKind::TaskCompletion,
        "dependency task",
        13,
    );
    // Revision change fences the active wait without creating a result or changing the new
    // revision's state.
    let revised = store
        .revise_task(
            &task.id,
            store.load_task(&task.id).unwrap().unwrap().record_revision,
            "Task binding revised",
            "New objective",
            Some("owner correction"),
            14,
        )
        .unwrap();
    assert_eq!(revised.current_revision, 2);
    let fenced_wait = store.load_wait("wait:binding-1").unwrap().unwrap();
    assert_eq!(fenced_wait.state, WaitingConditionState::Superseded);
    assert_eq!(fenced_wait.task_revision, 1);
    let late = store
        .observe_wait(
            "wait:binding-1",
            Some("late"),
            &WaitObservation::Satisfied {
                detail: "dependency_completed".into(),
            },
            15,
        )
        .unwrap();
    assert_eq!(late.outcome, WaitObservationOutcome::AlreadyClosed);
    assert!(late.result.is_none());
    let events = store
        .list_continuation_events(&ContinuationEventQuery {
            task_id: Some(task.id.clone()),
            include_fenced: true,
            limit: 20,
            ..Default::default()
        })
        .unwrap();
    let fence_event = events
        .iter()
        .find(|event| event.category == ContinuationEventCategory::WaitSuperseded)
        .expect("fenced event recorded");
    assert!(fence_event.fenced);
    assert_eq!(fence_event.task_revision, 1);
    assert_eq!(fence_event.recipient, "owner");
    assert!(fence_event.required_next_action.is_none());
    assert!(
        events
            .iter()
            .all(|event| event.category != ContinuationEventCategory::WaitSatisfied),
        "obsolete outcome never produced a satisfied event"
    );
    // A retried attempt fences the previous attempt's waits when a new attempt starts.
    let ready2 = store.load_task(&task.id).unwrap().unwrap();
    let attempt2 = begin(&store, &ready2, "attempt:binding-2", 20);
    let running2 = store.load_task(&task.id).unwrap().unwrap();
    store
        .transition_task(
            &task.id,
            running2.record_revision,
            TaskState::Waiting,
            21,
            None,
        )
        .unwrap();
    bound_wait(
        &store,
        "wait:binding-2",
        &task.id,
        Some(&attempt2.id),
        2,
        WaitKind::Compilation,
        "retry compilation",
        21,
    );
    // Retry while the old observer bound to attempt 2 remains active.
    let mut attempt3 =
        AttemptRecord::start("attempt:binding-3", &task.id, 2, "deepseek", 22).unwrap();
    attempt3.seal();
    store.start_attempt(&attempt3).unwrap();
    let retried_wait = store.load_wait("wait:binding-2").unwrap().unwrap();
    assert_eq!(retried_wait.state, WaitingConditionState::Superseded);
    assert_eq!(
        retried_wait.last_observation.as_deref(),
        Some("attempt_superseded")
    );
    let late_attempt = store
        .observe_wait(
            "wait:binding-2",
            Some("old-observer"),
            &WaitObservation::Satisfied {
                detail: "compilation_process_exited_zero".into(),
            },
            23,
        )
        .unwrap();
    assert_eq!(late_attempt.outcome, WaitObservationOutcome::AlreadyClosed);
    assert!(late_attempt.result.is_none());
    // A task-level wait without an attempt binding still yields a revision-bound result. The
    // task is running attempt 3 here; the wait itself is unbound to that attempt.
    let attempt3_now = store.load_task(&task.id).unwrap().unwrap();
    store
        .transition_task(
            &task.id,
            attempt3_now.record_revision,
            TaskState::Waiting,
            25,
            None,
        )
        .unwrap();
    let unattempted = WaitingConditionRecord::new(
        "wait:binding-unattempted",
        &task.id,
        None,
        WaitKind::ScheduledTime,
        "scheduled follow-up",
        25,
    )
    .unwrap();
    let mut unattempted = unattempted;
    unattempted.task_revision = 2;
    unattempted.seal();
    store.create_wait(&unattempted).unwrap();
    let satisfied = store
        .observe_wait(
            "wait:binding-unattempted",
            Some("due"),
            &WaitObservation::Satisfied {
                detail: "scheduled_time_reached".into(),
            },
            26,
        )
        .unwrap();
    assert_eq!(satisfied.outcome, WaitObservationOutcome::Satisfied);
    let result = satisfied.result.expect("result reference");
    assert_eq!(
        result.task_revision, 2,
        "result binds the waiting task revision"
    );
    assert_eq!(result.attempt_id, "");
    let event = store
        .list_continuation_events(&ContinuationEventQuery {
            waiting_id: Some("wait:binding-unattempted".into()),
            limit: 5,
            ..Default::default()
        })
        .unwrap()
        .remove(0);
    assert_eq!(event.task_revision, 2);
    assert_eq!(event.category, ContinuationEventCategory::WaitSatisfied);
    // A wait on a cancelled task receives nothing; late event after cancellation is closed.
    let cancel_task = create(&store, "task:cancel-wait", 40);
    let cancel_ready = store
        .transition_task(
            &cancel_task.id,
            cancel_task.record_revision,
            TaskState::Ready,
            41,
            None,
        )
        .unwrap();
    let cancel_attempt = begin(&store, &cancel_ready, "attempt:cancel", 42);
    let cancel_running = store.load_task(&cancel_task.id).unwrap().unwrap();
    store
        .transition_task(
            &cancel_task.id,
            cancel_running.record_revision,
            TaskState::Waiting,
            43,
            None,
        )
        .unwrap();
    bound_wait(
        &store,
        "wait:cancel-late",
        &cancel_task.id,
        Some(&cancel_attempt.id),
        1,
        WaitKind::ExternalProcess,
        "background process",
        43,
    );
    let cancel_task_now = store.load_task(&cancel_task.id).unwrap().unwrap();
    store
        .cancel_task(
            &cancel_task.id,
            cancel_task_now.record_revision,
            44,
            Some("owner cancelled"),
        )
        .unwrap();
    let cancelled_wait = store.load_wait("wait:cancel-late").unwrap().unwrap();
    assert_eq!(cancelled_wait.state, WaitingConditionState::Cancelled);
    let after_cancel = store
        .observe_wait(
            "wait:cancel-late",
            Some("late-after-cancel"),
            &WaitObservation::Satisfied {
                detail: "process_exited_zero".into(),
            },
            45,
        )
        .unwrap();
    assert_eq!(after_cancel.outcome, WaitObservationOutcome::AlreadyClosed);
    assert!(after_cancel.result.is_none());
    let cancel_events = store
        .list_continuation_events(&ContinuationEventQuery {
            waiting_id: Some("wait:cancel-late".into()),
            limit: 5,
            ..Default::default()
        })
        .unwrap();
    assert!(
        cancel_events
            .iter()
            .all(|event| event.category != ContinuationEventCategory::WaitSatisfied)
    );
}

#[test]
fn continuation_events_are_atomic_idempotent_and_deliver_until_acknowledged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.sqlite3");
    let store = SqliteTaskStore::open_or_create(&path).unwrap();
    let task = create(&store, "task:events", 10);
    let ready = store
        .transition_task(&task.id, task.record_revision, TaskState::Ready, 11, None)
        .unwrap();
    let attempt = begin(&store, &ready, "attempt:events", 12);
    let running = store.load_task(&task.id).unwrap().unwrap();
    store
        .transition_task(
            &task.id,
            running.record_revision,
            TaskState::Waiting,
            13,
            None,
        )
        .unwrap();
    bound_wait(
        &store,
        "wait:events",
        &task.id,
        Some(&attempt.id),
        1,
        WaitKind::Tests,
        "cargo test --workspace",
        13,
    );
    // Crash/fault before commit: observation and event publication are one transaction, so
    // neither the result nor the event appears and the retry records exactly one of each.
    store.inject_fault_once(StorageFault::DiskFullOnCommit);
    assert!(
        store
            .observe_wait(
                "wait:events",
                Some("test-exit"),
                &WaitObservation::Satisfied {
                    detail: "test_process_exited_zero".into(),
                },
                14,
            )
            .is_err()
    );
    assert_eq!(
        store.load_wait("wait:events").unwrap().unwrap().state,
        WaitingConditionState::Active
    );
    assert!(
        store
            .list_continuation_events(&ContinuationEventQuery {
                waiting_id: Some("wait:events".into()),
                limit: 5,
                ..Default::default()
            })
            .unwrap()
            .is_empty()
    );
    let satisfied = store
        .observe_wait(
            "wait:events",
            Some("test-exit"),
            &WaitObservation::Satisfied {
                detail: "test_process_exited_zero".into(),
            },
            15,
        )
        .unwrap();
    assert_eq!(satisfied.outcome, WaitObservationOutcome::Satisfied);
    let result_id = satisfied.result.as_ref().unwrap().id.clone();
    // A duplicate notification with the same key never creates a second event or result.
    let duplicate = store
        .observe_wait(
            "wait:events",
            Some("test-exit"),
            &WaitObservation::Satisfied {
                detail: "test_process_exited_zero".into(),
            },
            16,
        )
        .unwrap();
    assert_eq!(duplicate.outcome, WaitObservationOutcome::AlreadySatisfied);
    let events = store
        .list_continuation_events(&ContinuationEventQuery {
            waiting_id: Some("wait:events".into()),
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event.category, ContinuationEventCategory::WaitSatisfied);
    assert_eq!(event.task_revision, 1);
    assert_eq!(event.attempt_id.as_deref(), Some("attempt:events"));
    assert_eq!(event.recipient, "agent-a");
    assert_eq!(event.evidence_refs, vec![result_id.clone()]);
    assert_eq!(event.delivery_state, ContinuationDeliveryState::Pending);
    assert!(event.required_next_action.is_some());
    assert!(!event.fenced);
    assert!(event.verify_digest());
    // Delivery: claim marks delivered; a consumer crash before acknowledgement leaves the event
    // deliverable again (same id, delivery attempts increments) with no duplicate effect.
    let first_claim = store
        .claim_continuation_events(Some("agent-a"), 10, 20)
        .unwrap();
    assert_eq!(first_claim.len(), 1);
    assert_eq!(first_claim[0].id, event.id);
    assert_eq!(
        first_claim[0].delivery_state,
        ContinuationDeliveryState::Delivered
    );
    assert_eq!(first_claim[0].delivery_attempts, 1);
    let redelivered = store
        .claim_continuation_events(Some("agent-a"), 10, 21)
        .unwrap();
    assert_eq!(redelivered.len(), 1);
    assert_eq!(redelivered[0].id, event.id);
    assert_eq!(redelivered[0].delivery_attempts, 2);
    let acknowledged = store
        .acknowledge_continuation_event(&event.id, "agent-a", 22)
        .unwrap();
    assert_eq!(
        acknowledged.delivery_state,
        ContinuationDeliveryState::Acknowledged
    );
    assert_eq!(acknowledged.acknowledged_by.as_deref(), Some("agent-a"));
    let acknowledged_revision = acknowledged.record_revision;
    let repeat = store
        .acknowledge_continuation_event(&event.id, "agent-a", 23)
        .unwrap();
    assert_eq!(repeat.record_revision, acknowledged_revision);
    assert!(
        store
            .claim_continuation_events(Some("agent-a"), 10, 24)
            .unwrap()
            .is_empty()
    );
    // Reopen from disk: the authoritative event, result and acknowledgement survive.
    drop(store);
    let reopened = SqliteTaskStore::open_or_create(&path).unwrap();
    let persisted = reopened
        .load_continuation_event(&event.id)
        .unwrap()
        .expect("event durable");
    assert_eq!(
        persisted.delivery_state,
        ContinuationDeliveryState::Acknowledged
    );
    assert_eq!(persisted.task_revision, 1);
    // Cancelling an unacknowledged notification keeps the event record/evidence but prevents
    // any accepted effect; a later acknowledgement cannot resurrect it.
    let second = reopened
        .observe_wait(
            "wait:events",
            Some("late-extra"),
            &WaitObservation::Pending {
                detail: "ignored".into(),
            },
            25,
        )
        .unwrap();
    assert_eq!(second.outcome, WaitObservationOutcome::AlreadyClosed);
    let task2 = create(&reopened, "task:events-2", 30);
    let ready2 = reopened
        .transition_task(&task2.id, task2.record_revision, TaskState::Ready, 31, None)
        .unwrap();
    let attempt2 = begin(&reopened, &ready2, "attempt:events-2", 32);
    let running2 = reopened.load_task(&task2.id).unwrap().unwrap();
    reopened
        .transition_task(
            &task2.id,
            running2.record_revision,
            TaskState::Waiting,
            33,
            None,
        )
        .unwrap();
    bound_wait(
        &reopened,
        "wait:events-2",
        &task2.id,
        Some(&attempt2.id),
        1,
        WaitKind::Tests,
        "second wait",
        33,
    );
    let satisfied2 = reopened
        .observe_wait(
            "wait:events-2",
            Some("done"),
            &WaitObservation::Satisfied {
                detail: "test_process_exited_zero".into(),
            },
            34,
        )
        .unwrap();
    assert!(satisfied2.result.is_some());
    let event2 = reopened
        .list_continuation_events(&ContinuationEventQuery {
            waiting_id: Some("wait:events-2".into()),
            limit: 5,
            ..Default::default()
        })
        .unwrap()
        .remove(0);
    let cancelled = reopened.cancel_continuation_event(&event2.id, 35).unwrap();
    assert_eq!(
        cancelled.delivery_state,
        ContinuationDeliveryState::Cancelled
    );
    assert!(
        reopened
            .claim_continuation_events(Some("agent-a"), 10, 36)
            .unwrap()
            .is_empty()
    );
    let ack_cancelled = reopened
        .acknowledge_continuation_event(&event2.id, "agent-a", 37)
        .unwrap();
    assert_eq!(
        ack_cancelled.delivery_state,
        ContinuationDeliveryState::Cancelled
    );
    let event2_loaded = reopened
        .load_continuation_event(&event2.id)
        .unwrap()
        .unwrap();
    assert_eq!(event2_loaded.evidence_refs, event2.evidence_refs);
    assert_eq!(
        event2_loaded.delivery_state,
        ContinuationDeliveryState::Cancelled
    );
    let task2_after = reopened.load_task("task:events-2").unwrap().unwrap();
    assert_ne!(task2_after.state, TaskState::Completed);
}

#[test]
fn time_observation_ordering_is_deterministic_across_deadline_suspension_and_clock_movement() {
    // Scheduled before deadline: reached scheduled time wins even when observed late past both.
    assert_eq!(
        evaluate_time_observation(50, Some(100), Some(60)),
        WaitObservation::Pending {
            detail: "scheduled_time_not_reached".into()
        }
    );
    assert_eq!(
        evaluate_time_observation(60, Some(100), Some(60)),
        WaitObservation::Satisfied {
            detail: "scheduled_time_reached".into()
        }
    );
    assert_eq!(
        evaluate_time_observation(10_000, Some(100), Some(60)),
        WaitObservation::Satisfied {
            detail: "scheduled_time_reached".into()
        },
        "delayed observation after suspension still sees the scheduled event before the deadline"
    );
    // Scheduled after deadline: the deadline expires first and a late observation never turns it
    // into success.
    assert_eq!(
        evaluate_time_observation(99, Some(100), Some(200)),
        WaitObservation::Pending {
            detail: "scheduled_time_not_reached".into()
        }
    );
    assert_eq!(
        evaluate_time_observation(100, Some(100), Some(200)),
        WaitObservation::TimedOut
    );
    assert_eq!(
        evaluate_time_observation(10_000, Some(100), Some(200)),
        WaitObservation::TimedOut
    );
    // Identical timestamps: the scheduled instant wins exactly at the boundary.
    assert_eq!(
        evaluate_time_observation(99, Some(100), Some(100)),
        WaitObservation::Pending {
            detail: "scheduled_time_not_reached".into()
        }
    );
    assert_eq!(
        evaluate_time_observation(100, Some(100), Some(100)),
        WaitObservation::Satisfied {
            detail: "scheduled_time_reached".into()
        }
    );
    // Deadline only, and clock movement backwards keeps an active wait pending.
    assert_eq!(
        evaluate_time_observation(150, Some(100), None),
        WaitObservation::TimedOut
    );
    assert_eq!(
        evaluate_time_observation(90, Some(100), None),
        WaitObservation::Pending {
            detail: "scheduled_time_not_reached".into()
        }
    );
    assert_eq!(
        evaluate_time_observation(40, Some(100), Some(60)),
        WaitObservation::Pending {
            detail: "scheduled_time_not_reached".into()
        },
        "a clock moving backwards keeps an active wait pending, never falsely satisfied"
    );
    // Timeout never produces a result reference through the store's timeout path.
    let (_dir, store) = store();
    let task = create(&store, "task:time-order", 10);
    let ready = store
        .transition_task(&task.id, task.record_revision, TaskState::Ready, 11, None)
        .unwrap();
    store
        .transition_task(
            &task.id,
            ready.record_revision,
            TaskState::Waiting,
            12,
            None,
        )
        .unwrap();
    let mut wait = WaitingConditionRecord::new(
        "wait:time-order",
        &task.id,
        None,
        WaitKind::ScheduledTime,
        "scheduled check with deadline",
        12,
    )
    .unwrap();
    wait.task_revision = 1;
    wait.deadline_at = Some(100);
    wait.event_source = WaitEventSource::Time { at: 200 };
    wait.seal();
    store.create_wait(&wait).unwrap();
    let timed_out = store
        .observe_wait("wait:time-order", None, &WaitObservation::TimedOut, 10_000)
        .unwrap();
    assert_eq!(timed_out.outcome, WaitObservationOutcome::TimedOut);
    assert!(timed_out.result.is_none());
    let task_after = store.load_task(&task.id).unwrap().unwrap();
    assert_eq!(task_after.state, TaskState::AwaitingOwner);
    assert!(task_after.latest_result.is_none());
}

#[test]
fn continuation_omissions_report_categories_counts_and_retrieval_references() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
    let now = 2_000;
    let mut task = DurableTaskRecord::new(
        "task:omissions",
        "Continuation omission reporting",
        "Verify that omissions are explicit and retrievable by bounded reference.",
        "feature",
        "engineering",
        now,
    )
    .unwrap();
    task.responsible_agent_id = Some("deepseek".into());
    task.seal();
    let mut revision = task
        .new_revision(
            "Continuation omission reporting",
            &task.objective,
            now,
            None,
        )
        .unwrap();
    revision.acceptance_criteria = (0..12).map(|i| format!("criterion {i}")).collect();
    revision.exclusions = (0..10).map(|i| format!("exclusion {i}")).collect();
    revision.required_permissions = (0..10).map(|i| format!("permission.{i}")).collect();
    store.create_task(&task, &revision).unwrap();
    let ready = store
        .transition_task(&task.id, 1, TaskState::Ready, now + 1, None)
        .unwrap();
    store
        .transition_task(
            &task.id,
            ready.record_revision,
            TaskState::Waiting,
            now + 2,
            None,
        )
        .unwrap();
    for index in 0..10 {
        let mut wait = WaitingConditionRecord::new(
            &format!("wait:omit-{index:02}"),
            &task.id,
            None,
            WaitKind::Compilation,
            &format!("compilation step {index}"),
            now + 10 + index,
        )
        .unwrap();
        wait.task_revision = 1;
        wait.attempt_agent_id = Some("deepseek".into());
        wait.seal();
        store.create_wait(&wait).unwrap();
    }
    let evidence_store = EvidenceStore::new(dir.path().join("evidence"));
    for index in 0..10 {
        evidence_store
            .record(
                &store,
                &task.id,
                None,
                "log",
                &format!("build log {index}"),
                Some("bounded evidence"),
                format!("content-{index}").as_bytes(),
                now + 100 + index,
            )
            .unwrap();
    }
    let package = store.continuation(&task.id).unwrap().unwrap();
    assert!(
        package.serialized_size_bytes() <= CONTINUATION_HARD_LIMIT_BYTES,
        "package stays inside the hard bound: {}",
        package.serialized_size_bytes()
    );
    assert!(package.requires_review_before_continue);
    assert_eq!(
        package.waiting_conditions.len(),
        MAX_CONTINUATION_ITEMS_FOR_TEST
    );
    let omission = |category: &str| {
        package
            .omissions
            .iter()
            .find(|entry| entry.category == category)
            .unwrap_or_else(|| {
                panic!(
                    "missing omission category {category}: {:?}",
                    package.omissions
                )
            })
    };
    let waits = omission("waiting_conditions");
    assert_eq!(waits.omitted, 2);
    assert!(waits.safety_critical);
    assert_eq!(waits.retrieval_ref, "task:omissions#waits");
    assert_eq!(package.blockers.len(), 8);
    assert!(
        package
            .omissions
            .iter()
            .all(|entry| entry.category != "blockers"),
        "blocker entries derive from the waits already reported in waiting_conditions"
    );
    let remaining = omission("remaining_work");
    assert_eq!(remaining.omitted, 4);
    assert!(!remaining.safety_critical);
    let exclusions = omission("exclusions");
    assert_eq!(exclusions.omitted, 2);
    assert!(exclusions.safety_critical);
    let permissions = omission("required_permissions");
    assert_eq!(permissions.omitted, 2);
    assert!(permissions.safety_critical);
    let evidence = omission("evidence");
    assert_eq!(evidence.omitted, 2);
    assert!(!evidence.safety_critical);
    assert_eq!(evidence.retrieval_ref, "task:omissions#evidence");
    let artifacts = omission("artifacts");
    assert_eq!(artifacts.omitted, 2);
    // Retrieval by bounded references recovers every omitted item deterministically.
    let mut retrieved_wait_ids = Vec::new();
    let mut offset = 0usize;
    loop {
        let page = store
            .continuation_section(&task.id, "waits", offset, 4)
            .unwrap();
        assert_eq!(page.total_items, 10);
        assert_eq!(page.retrieval_ref, "task:omissions#waits");
        for item in &page.items {
            retrieved_wait_ids.push(item["id"].as_str().unwrap().to_string());
        }
        if !page.has_more {
            break;
        }
        offset = page.next_offset.expect("next offset when more items exist");
    }
    assert_eq!(retrieved_wait_ids.len(), 10);
    let mut sorted = retrieved_wait_ids.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        10,
        "every wait retrievable once, bounded pages"
    );
    let evidence_page = store
        .continuation_section(&task.id, "evidence", 0, 50)
        .unwrap();
    assert_eq!(evidence_page.total_items, 10);
    assert_eq!(evidence_page.items.len(), 10);
    assert!(!evidence_page.has_more);
    let revision_page = store
        .continuation_section(&task.id, "revisions", 0, 5)
        .unwrap();
    assert_eq!(revision_page.total_items, 1);
    assert_eq!(
        store
            .continuation_section(&task.id, "unknown", 0, 5)
            .unwrap_err()
            .code(),
        "invalid_input"
    );
    assert_eq!(
        store
            .continuation_section(&task.id, "evidence", 300, 10)
            .unwrap_err()
            .code(),
        "invalid_input"
    );
    // Owner-decision overflow is reported separately and remains safety-critical.
    let owner_task = create(&store, "task:owner-omissions", 3_000);
    let owner_ready = store
        .transition_task(
            &owner_task.id,
            owner_task.record_revision,
            TaskState::Ready,
            3_001,
            None,
        )
        .unwrap();
    store
        .transition_task(
            &owner_task.id,
            owner_ready.record_revision,
            TaskState::AwaitingOwner,
            3_002,
            None,
        )
        .unwrap();
    for index in 0..10 {
        let mut wait = WaitingConditionRecord::new(
            &format!("wait:owner-omit-{index:02}"),
            &owner_task.id,
            None,
            WaitKind::OwnerApproval,
            &format!("owner decision {index}"),
            3_010 + index,
        )
        .unwrap();
        wait.task_revision = 1;
        wait.resumption_requires_owner = true;
        wait.seal();
        store.create_wait(&wait).unwrap();
    }
    let owner_package = store.continuation(&owner_task.id).unwrap().unwrap();
    let owner_omission = owner_package
        .omissions
        .iter()
        .find(|entry| entry.category == "pending_owner_decisions")
        .expect("owner decision overflow reported");
    // Eight owner-decision waits plus the synthetic AwaitingOwner next-action entry fill the
    // eight-item list; the ninth owner decision is omitted and reported.
    assert_eq!(owner_omission.omitted, 1);
    assert!(owner_omission.safety_critical);
    assert!(owner_package.requires_review_before_continue);
    // A package with nothing omitted keeps the review flag false.
    let small = create(&store, "task:small-cont", 4_000);
    let small_package = store.continuation(&small.id).unwrap().unwrap();
    assert!(small_package.omissions.is_empty());
    assert!(!small_package.requires_review_before_continue);
}

const MAX_CONTINUATION_ITEMS_FOR_TEST: usize = 8;

#[test]
fn continuation_reports_exact_evidence_counts_beyond_fetch_bound_and_unknown_is_not_complete() {
    use crate::task_continuation::{OmissionCompleteness, build_continuation};
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
    let now = 5_000;
    let task = create(&store, "task:evidence-bound", now);
    for index in 0..70 {
        store
            .record_evidence(&EvidenceReference {
                id: format!("evidence:bound:{index:02}"),
                task_id: task.id.clone(),
                attempt_id: None,
                kind: "log".into(),
                label: format!("build output {index:02}"),
                location_ref: Some(format!("file-{index:02}.bin")),
                digest: Some("d".repeat(64)),
                size_bytes: Some(128),
                summary: Some("bounded summary".into()),
                created_at: now + index,
            })
            .unwrap();
    }
    assert_eq!(store.count_evidence(&task.id).unwrap(), 70);
    let package = store.continuation(&task.id).unwrap().unwrap();
    assert_eq!(package.schema_version, 3);
    assert_eq!(package.evidence_refs.len(), 8);
    assert_eq!(package.evidence_coverage.returned, 8);
    assert_eq!(package.evidence_coverage.total_known, Some(70));
    assert_eq!(
        package.evidence_coverage.completeness,
        OmissionCompleteness::Exact
    );
    assert_eq!(package.evidence_coverage.omitted, 62);
    assert!(!package.evidence_coverage.complete);
    assert!(package.evidence_coverage.further_retrieval);
    let evidence = package
        .omissions
        .iter()
        .find(|entry| entry.category == "evidence")
        .expect("evidence omission reported");
    assert_eq!(evidence.omitted, 62);
    assert_eq!(evidence.returned, 8);
    assert_eq!(evidence.total_known, Some(70));
    assert_eq!(evidence.completeness, OmissionCompleteness::Exact);
    assert_eq!(evidence.known_minimum, 70);
    assert!(evidence.further_retrieval);
    assert!(!evidence.safety_critical);
    // Retrieval pages remain exact and reach every omitted item.
    let page = store
        .continuation_section(&task.id, "evidence", 64, 10)
        .unwrap();
    assert_eq!(page.total_items, 70);
    assert_eq!(page.items.len(), 6);
    assert!(!page.has_more);
    // Unknown authoritative total must never be reported as complete.
    let fetched = store.list_evidence(&task.id, 64).unwrap();
    let unknown = build_continuation(
        &store.load_task(&task.id).unwrap().unwrap(),
        &store
            .list_revisions(&task.id)
            .unwrap()
            .into_iter()
            .next()
            .unwrap(),
        &store.list_attempts(&task.id).unwrap(),
        &store.list_waits(&task.id).unwrap(),
        &fetched,
        None,
        now,
    );
    let coverage = &unknown.evidence_coverage;
    assert_eq!(coverage.completeness, OmissionCompleteness::Unknown);
    assert_eq!(coverage.total_known, None);
    assert_eq!(coverage.returned, 8);
    assert_eq!(coverage.known_minimum, 64);
    assert_eq!(coverage.omitted, 56);
    assert!(coverage.further_retrieval);
    assert!(!coverage.complete);
    let omission = unknown
        .omissions
        .iter()
        .find(|entry| entry.category == "evidence")
        .unwrap();
    assert_eq!(omission.completeness, OmissionCompleteness::Unknown);
    assert!(omission.total_known.is_none());
    assert_eq!(omission.known_minimum, 64);
    assert!(omission.further_retrieval);
}
