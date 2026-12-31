//! ORD.3 regression and acceptance tests: interventions, impact analysis and revision-aware work.

use super::*;
use crate::durable_tasks::{SqliteTaskStore, TaskState};
use crate::session_store::{SESSION_DATABASE_FILE, profile_identity};
use std::path::PathBuf;
use tempfile::TempDir;

struct Fixture {
    #[allow(dead_code)]
    dir: TempDir,
    #[allow(dead_code)]
    profile_dir: PathBuf,
    store: SqliteTaskStore,
    service: OrderService,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let profile_dir = dir.path().join("profile");
        std::fs::create_dir_all(&profile_dir).unwrap();
        let profile_id = profile_identity(&profile_dir);
        let store =
            SqliteTaskStore::open_for_profile(profile_dir.join(SESSION_DATABASE_FILE), &profile_id)
                .unwrap();
        let service = OrderService::new(store.clone(), dir.path().join("orders"));
        Self {
            dir,
            profile_dir,
            store,
            service,
        }
    }

    fn owner(&self) -> OrderActor {
        OrderActor::owner()
    }

    fn external(&self, id: &str) -> OrderActor {
        OrderActor::external(id).unwrap()
    }

    fn reopen(&self) -> OrderService {
        let profile_id = profile_identity(&self.profile_dir);
        let store = SqliteTaskStore::open_for_profile(
            self.profile_dir.join(SESSION_DATABASE_FILE),
            &profile_id,
        )
        .unwrap();
        OrderService::new(store, self.dir.path().join("orders"))
    }

    fn create_order(&self, requester: &str, title: &str, assignment: &str, now: i64) -> String {
        self.service
            .create_order(
                &self.owner(),
                CreateOrderRequest {
                    requester_id: Some(requester.into()),
                    title: title.into(),
                    description: format!("{title} description"),
                    assignment: assignment.into(),
                    acceptance_criteria: vec!["Verified acceptance evidence".into()],
                },
                now,
            )
            .unwrap()
            .order
            .id
    }

    fn invite(&self, order: &str, principal: &str, role: OrderRole, now: i64) {
        self.service
            .invite_participant(
                &self.owner(),
                order,
                InviteParticipantRequest {
                    principal_id: principal.into(),
                    role,
                    capabilities: None,
                },
                now,
            )
            .unwrap();
    }

    fn submit_task(
        &self,
        actor: &OrderActor,
        order: &str,
        title: &str,
        objective: &str,
        worker: Option<&str>,
        now: i64,
    ) -> String {
        let view = self
            .service
            .submit_task(
                actor,
                order,
                SubmitTaskRequest {
                    title: title.into(),
                    objective: objective.into(),
                    task_type: None,
                    domain: None,
                    responsible_worker_id: worker.map(str::to_string),
                    parent_task_id: None,
                },
                now,
            )
            .unwrap();
        view.link.task_id
    }
}

fn run_task_to_running(
    fx: &Fixture,
    actor: &OrderActor,
    order: &str,
    task_id: &str,
    now: i64,
) -> u64 {
    let view = fx
        .service
        .transition_task(
            actor,
            order,
            task_id,
            fx.store
                .load_task(task_id)
                .unwrap()
                .unwrap()
                .record_revision,
            TaskState::Ready,
            None,
            now,
        )
        .unwrap();
    let view = fx
        .service
        .transition_task(
            actor,
            order,
            task_id,
            view.task.unwrap().record_revision,
            TaskState::Running,
            None,
            now + 1,
        )
        .unwrap();
    view.task.unwrap().record_revision
}

#[test]
fn late_task_evidence_preserves_originating_revision_and_does_not_satisfy_new_revision() {
    let fx = Fixture::new();
    let order = fx.create_order(
        "customer.alpha",
        "Build storage",
        "Implement and verify SQLite storage.",
        1_900_000_000,
    );
    fx.service
        .activate_order(&fx.owner(), &order, 1_900_000_001)
        .unwrap();
    fx.invite(&order, "agent.worker", OrderRole::Worker, 1_900_000_002);
    let worker = fx.external("agent.worker");
    let task_id = fx.submit_task(
        &worker,
        &order,
        "Implement SQLite storage",
        "Create the initial SQLite persistence layer and tests.",
        Some("agent.worker"),
        1_900_000_003,
    );
    assert_eq!(
        fx.service
            .list_tasks(&worker, &order)
            .unwrap()
            .iter()
            .find(|view| view.link.task_id == task_id)
            .unwrap()
            .link
            .assignment_revision,
        1
    );
    run_task_to_running(&fx, &worker, &order, &task_id, 1_900_000_004);
    // Accept an assignment change before the original task reports evidence.
    let change = fx
        .service
        .request_assignment_change(
            &fx.owner(),
            &order,
            AssignmentChangeRequest {
                title: "PostgreSQL alongside SQLite".into(),
                description: "Support PostgreSQL as an additional backend.".into(),
                assignment: "Implement PostgreSQL support alongside SQLite storage.".into(),
                reason: "The requester now needs PostgreSQL too.".into(),
                acceptance_criteria: None,
            },
            1_900_000_010,
        )
        .unwrap();
    let accepted = fx
        .service
        .accept_assignment_change(&fx.owner(), &order, &change.id, None, 1_900_000_011)
        .unwrap();
    assert_eq!(accepted.order.current_assignment_revision, 2);
    // Successful evidence arrives late from the rev-1 task: it keeps rev 1 provenance and is not
    // treated as rev-2 verification merely because rev 2 is active when it arrives.
    let receipt = fx
        .service
        .record_task_evidence(
            &worker,
            &order,
            &task_id,
            RecordTaskEvidenceRequest {
                kind: "test_output".into(),
                label: "SQLite storage tests".into(),
                summary: Some("All SQLite storage tests passed".into()),
                location_ref: Some("artifact:evidence/sqlite-tests.txt".into()),
                digest: None,
                size_bytes: None,
            },
            1_900_000_012,
        )
        .unwrap();
    assert_eq!(receipt.evidence.task_id, task_id);
    assert_eq!(
        receipt.assignment_revision, 1,
        "evidence must retain the originating task assignment revision, not the active revision"
    );
    let page = fx
        .service
        .events(
            &worker,
            &order,
            &OrderEventQuery {
                after_seq: 0,
                limit: Some(200),
            },
        )
        .unwrap();
    let evidence_event = page
        .events
        .iter()
        .rev()
        .find(|event| event.kind == "task_evidence_recorded")
        .unwrap();
    assert_eq!(evidence_event.assignment_revision, 1);
}

fn task_state(fx: &Fixture, task_id: &str) -> TaskState {
    fx.store.load_task(task_id).unwrap().unwrap().state
}

fn transition_ready(fx: &Fixture, actor: &OrderActor, order: &str, task_id: &str, now: i64) {
    let rev = fx
        .store
        .load_task(task_id)
        .unwrap()
        .unwrap()
        .record_revision;
    fx.service
        .transition_task(actor, order, task_id, rev, TaskState::Ready, None, now)
        .unwrap();
}

fn start_running(fx: &Fixture, actor: &OrderActor, order: &str, task_id: &str, now: i64) {
    transition_ready(fx, actor, order, task_id, now);
    let view = fx.service.list_tasks(actor, order).unwrap();
    let rev = view
        .iter()
        .find(|item| item.link.task_id == task_id)
        .unwrap()
        .task
        .as_ref()
        .unwrap()
        .record_revision;
    fx.service
        .transition_task(
            actor,
            order,
            task_id,
            rev,
            TaskState::Running,
            None,
            now + 1,
        )
        .unwrap();
}

fn complete_with_evidence(
    fx: &Fixture,
    actor: &OrderActor,
    order: &str,
    task_id: &str,
    label: &str,
    now: i64,
) -> (String, OrderTaskView) {
    let receipt = fx
        .service
        .record_task_evidence(
            actor,
            order,
            task_id,
            RecordTaskEvidenceRequest {
                kind: "test_output".into(),
                label: label.into(),
                summary: Some(format!("{label}: all passed")),
                location_ref: Some("artifact:evidence/storage-tests.txt".into()),
                digest: None,
                size_bytes: None,
            },
            now,
        )
        .unwrap();
    let rev = fx
        .store
        .load_task(task_id)
        .unwrap()
        .unwrap()
        .record_revision;
    let completed = fx
        .service
        .complete_task_with_verified_result(
            actor,
            order,
            task_id,
            rev,
            CompleteTaskRequest {
                summary: format!("{label} verified"),
                verification_code: "regression_suite".into(),
                evidence_refs: vec![receipt.evidence.id.clone()],
                note: Some("verified result".into()),
            },
            now + 1,
        )
        .unwrap();
    (receipt.evidence.id, completed)
}

#[test]
fn ord3_mandatory_acceptance_postgresql_alongside_sqlite_with_mailbox_dependency() {
    let fx = Fixture::new();
    let owner = fx.owner();
    let requester = fx.external("customer.alpha");
    let worker = fx.external("agent.worker");
    let tester = fx.external("agent.tester");
    let order = fx.create_order(
        "customer.alpha",
        "Build SQLite storage",
        "Implement and verify SQLite storage for the order workspace.",
        1_900_100_000,
    );
    fx.service
        .activate_order(&owner, &order, 1_900_100_001)
        .unwrap();
    fx.invite(&order, "agent.worker", OrderRole::Worker, 1_900_100_002);
    fx.invite(&order, "agent.tester", OrderRole::Observer, 1_900_100_003);

    // Completed, verified SQLite storage under assignment revision 1.
    let storage_task = fx.submit_task(
        &worker,
        &order,
        "Implement SQLite storage layer",
        "Create the initial SQLite persistence layer and storage tests.",
        Some("agent.worker"),
        1_900_100_010,
    );
    run_task_to_running(&fx, &worker, &order, &storage_task, 1_900_100_011);
    let artifact = fx
        .service
        .write_task_artifact(
            &worker,
            &order,
            &storage_task,
            WriteArtifactRequest {
                path: "storage/sqlite.rs".into(),
                content: "// SQLite storage backend and interface\npub fn open_sqlite() {}\n"
                    .into(),
                expected_revision: 0,
                summary: Some("SQLite storage implementation".into()),
            },
            1_900_100_020,
        )
        .unwrap();
    assert_eq!(artifact.revision.assignment_revision, 1);
    assert_eq!(
        artifact.revision.origin_task_id.as_deref(),
        Some(storage_task.as_str())
    );
    let (sqlite_evidence, storage_done) = complete_with_evidence(
        &fx,
        &worker,
        &order,
        &storage_task,
        "SQLite storage tests",
        1_900_100_030,
    );
    assert_eq!(
        storage_done.task.as_ref().unwrap().state,
        TaskState::Completed
    );
    assert_eq!(storage_done.link.assignment_revision, 1);

    // Mailbox work is currently in progress and depends on the storage layer; independent
    // documentation work has no dependency on affected storage work.
    let mailbox_task = fx.submit_task(
        &worker,
        &order,
        "Implement mailbox interface",
        "Build mailbox screens and message adapters.",
        Some("agent.worker"),
        1_900_100_040,
    );
    let docs_task = fx.submit_task(
        &worker,
        &order,
        "Prepare release checklist",
        "Draft user documentation checklist and glossary.",
        Some("agent.worker"),
        1_900_100_041,
    );
    start_running(&fx, &worker, &order, &mailbox_task, 1_900_100_042);
    start_running(&fx, &worker, &order, &docs_task, 1_900_100_044);
    fx.service
        .add_task_dependency(
            &worker,
            &order,
            AddTaskDependencyRequest {
                task_id: mailbox_task.clone(),
                depends_on_task_id: storage_task.clone(),
            },
            1_900_100_046,
        )
        .unwrap();

    // A sleeping/disconnected tester has not delivered events yet.
    let tester_status_before = fx.service.event_delivery_status(&tester, &order).unwrap();
    assert_eq!(tester_status_before.my_delivered_seq, 0);

    // Requester proposes PostgreSQL alongside SQLite. Proposal records checkpoint + impact and
    // pauses dependent mailbox work safely; independent documentation work continues.
    let change = fx
        .service
        .request_assignment_change(
            &requester,
            &order,
            AssignmentChangeRequest {
                title: "Add PostgreSQL alongside SQLite".into(),
                description: "Support PostgreSQL as an additional storage backend.".into(),
                assignment: "Implement PostgreSQL support alongside SQLite storage, including migrations and compatibility checks.".into(),
                reason: "The requester also needs PostgreSQL storage.".into(),
                acceptance_criteria: Some(vec![
                    "SQLite and PostgreSQL storage contracts pass regression tests".into(),
                ]),
            },
            1_900_100_050,
        )
        .unwrap();
    assert_eq!(change.status, ChangeRequestStatus::Requested);
    assert_eq!(change.stage, ChangeLifecycleStage::ImpactReady);
    assert!(change.checkpoint_id.is_some());
    let impact = change.impact.as_ref().unwrap();
    assert!(!impact.empty_adaptation_set);
    assert!(impact.affected_completed_task_ids.contains(&storage_task));
    assert!(
        impact
            .affected_artifact_paths
            .contains(&"storage/sqlite.rs".to_string())
    );
    assert!(impact.blocked_task_ids.contains(&mailbox_task));
    assert!(!impact.blocked_task_ids.contains(&docs_task));
    assert!(impact.dependencies.iter().any(|dep| {
        dep.task_id == mailbox_task && dep.depends_on_task_id == storage_task && dep.affected
    }));
    let storage_item = impact
        .completed_work
        .iter()
        .find(|item| item.subject_id.as_deref() == Some(storage_task.as_str()))
        .unwrap();
    assert_eq!(
        storage_item.classification,
        ImpactClassification::RequiresModification
    );
    assert_eq!(storage_item.nature, ImpactNature::Adaptation);
    assert!(storage_item.historical_evidence_preserved);
    assert_eq!(storage_item.origin_assignment_revision, Some(1));
    let mailbox_future = impact
        .future_work
        .iter()
        .find(|item| item.subject_id.as_deref() == Some(mailbox_task.as_str()))
        .unwrap();
    assert_eq!(
        mailbox_future.classification,
        ImpactClassification::RequiresModification
    );
    let docs_future = impact
        .future_work
        .iter()
        .find(|item| item.subject_id.as_deref() == Some(docs_task.as_str()))
        .unwrap();
    assert_eq!(docs_future.classification, ImpactClassification::StillValid);
    assert_eq!(docs_future.nature, ImpactNature::Independent);
    let evidence_item = impact
        .completed_work
        .iter()
        .find(|item| item.subject_id.as_deref() == Some(sqlite_evidence.as_str()))
        .unwrap();
    assert!(evidence_item.historical_evidence_preserved);
    assert_eq!(evidence_item.origin_assignment_revision, Some(1));

    assert_eq!(task_state(&fx, &mailbox_task), TaskState::Blocked);
    assert_eq!(task_state(&fx, &docs_task), TaskState::Running);
    assert_eq!(task_state(&fx, &storage_task), TaskState::Completed);
    // Blocked dependent work cannot be resumed or publish evidence/artifacts early.
    let blocked_rev = fx
        .store
        .load_task(&mailbox_task)
        .unwrap()
        .unwrap()
        .record_revision;
    assert_eq!(
        fx.service
            .transition_task(
                &worker,
                &order,
                &mailbox_task,
                blocked_rev,
                TaskState::Ready,
                None,
                1_900_100_051
            )
            .unwrap_err()
            .code(),
        "order_task_blocked_pending_adaptation"
    );
    assert_eq!(
        fx.service
            .write_task_artifact(
                &worker,
                &order,
                &mailbox_task,
                WriteArtifactRequest {
                    path: "mailbox/old_result.txt".into(),
                    content: "obsolete".into(),
                    expected_revision: 0,
                    summary: None,
                },
                1_900_100_052,
            )
            .unwrap_err()
            .code(),
        "order_task_blocked_pending_adaptation"
    );

    // Intervention reaches all authorized participants, including the sleeping observer, with
    // idempotent replay and delivery separate from acknowledgement.
    let tester_page = fx
        .service
        .deliver_events(&tester, &order, 0, Some(200), 1_900_100_060)
        .unwrap();
    assert!(
        tester_page
            .events
            .iter()
            .any(|event| event.kind == "change_requested")
    );
    assert!(
        tester_page
            .events
            .iter()
            .any(|event| event.kind == "change_impact_ready")
    );
    assert!(
        tester_page
            .events
            .iter()
            .any(|event| event.kind == "task_blocked_for_intervention")
    );
    assert!(tester_page.delivered_seq > 0);
    assert_eq!(tester_page.acknowledged_seq, 0);
    let status = fx.service.event_delivery_status(&tester, &order).unwrap();
    assert_eq!(status.my_delivered_seq, tester_page.delivered_seq);
    assert_eq!(status.my_acknowledged_seq, 0);
    assert!(
        status
            .participants
            .iter()
            .any(|row| { row.principal_id == "agent.worker" && row.pending_seq > 0 })
    );
    let replay = fx
        .service
        .deliver_events(&tester, &order, 0, Some(200), 1_900_100_061)
        .unwrap();
    let ids_a: Vec<&str> = tester_page
        .events
        .iter()
        .map(|event| event.id.as_str())
        .collect();
    let ids_b: Vec<&str> = replay
        .events
        .iter()
        .map(|event| event.id.as_str())
        .collect();
    assert_eq!(
        ids_a, ids_b,
        "duplicate delivery replays identical event identities"
    );
    assert_eq!(replay.delivered_seq, tester_page.delivered_seq);

    // Requester can inspect readable impact before deciding scope.
    let report = fx
        .service
        .impact_report(&requester, &order, &change.id)
        .unwrap();
    assert!(report.content.contains("SQLite storage layer"));
    assert!(report.content.contains("requires_modification"));
    assert!(report.content.contains(&mailbox_task));
    assert!(report.content.contains(&docs_task));
    assert!(
        report
            .content
            .contains("historical evidence preserved: yes")
    );
    assert!(report.content.contains("not estimated"));
    assert!(
        report
            .content
            .contains("not reclassified as an original defect")
    );

    // Requester approves scope; revised assignment r2 published; adaptation gate opens.
    let before_accept = fx.service.get_order(&requester, &order).unwrap();
    let accepted = fx
        .service
        .accept_assignment_change(
            &requester,
            &order,
            &change.id,
            Some(before_accept.order.record_revision),
            1_900_100_070,
        )
        .unwrap();
    assert_eq!(accepted.order.current_assignment_revision, 2);
    let accepted_change = accepted
        .change_requests
        .iter()
        .find(|item| item.id == change.id)
        .unwrap();
    assert_eq!(accepted_change.status, ChangeRequestStatus::Accepted);
    assert_eq!(accepted_change.stage, ChangeLifecycleStage::Approved);
    let adaptation = accepted_change.adaptation.as_ref().unwrap();
    assert_eq!(adaptation.status, AdaptationStatus::Required);
    assert_eq!(adaptation.assignment_revision, 2);
    assert!(!adaptation.items.is_empty());
    assert_eq!(task_state(&fx, &mailbox_task), TaskState::Blocked);
    assert_eq!(task_state(&fx, &docs_task), TaskState::Running);

    // Old SQLite evidence remains preserved with its original provenance, not rev-2 verification.
    let detail_after_accept = fx.service.get_order(&worker, &order).unwrap();
    let prov = detail_after_accept
        .evidence_provenance
        .iter()
        .find(|record| record.evidence_id == sqlite_evidence)
        .unwrap();
    assert_eq!(prov.origin_assignment_revision, 1);
    assert_eq!(prov.received_assignment_revision, 1);
    assert!(prov.verify_digest());
    // Explicit compatibility review is required before reuse across revisions.
    let compatibility = fx
        .service
        .review_evidence_compatibility(
            &worker,
            &order,
            ReviewEvidenceCompatibilityRequest {
                evidence_id: sqlite_evidence.clone(),
                target_assignment_revision: Some(2),
                compatible: true,
                rationale:
                    "SQLite contract preserved and re-verified for both backends after adaptation."
                        .into(),
                change_request_id: Some(change.id.clone()),
            },
            1_900_100_071,
        )
        .unwrap();
    assert!(compatibility.compatible);

    // Tests must be written/updated before adaptation implementation; verification is last.
    assert_eq!(
        fx.service
            .record_adaptation_implementation(
                &worker,
                &order,
                &change.id,
                RecordAdaptationImplementationRequest {
                    summary: "Premature adaptation".into(),
                    artifact_paths: vec!["storage/sqlite.rs".into()],
                },
                1_900_100_080,
            )
            .unwrap_err()
            .code(),
        "order_adaptation_invalid_transition"
    );
    let tested = fx
        .service
        .record_adaptation_tests(
            &worker,
            &order,
            &change.id,
            RecordAdaptationTestsRequest {
                summary: "Storage contract tests updated first for SQLite and PostgreSQL".into(),
                test_refs: vec![
                    "tests/storage_sqlite_contract".into(),
                    "tests/storage_postgres_contract".into(),
                ],
            },
            1_900_100_081,
        )
        .unwrap();
    let tested_adapt = tested.adaptation.as_ref().unwrap();
    assert_eq!(tested_adapt.status, AdaptationStatus::TestsUpdated);
    assert_eq!(tested.stage, ChangeLifecycleStage::Adapting);
    let implemented = fx
        .service
        .record_adaptation_implementation(
            &worker,
            &order,
            &change.id,
            RecordAdaptationImplementationRequest {
                summary: "Existing storage layer generalized and PostgreSQL adapter added".into(),
                artifact_paths: vec!["storage/sqlite.rs".into(), "storage/postgres.rs".into()],
            },
            1_900_100_082,
        )
        .unwrap();
    assert_eq!(
        implemented.adaptation.as_ref().unwrap().status,
        AdaptationStatus::Adapted
    );
    assert_eq!(implemented.stage, ChangeLifecycleStage::Verifying);
    // A failed regression keeps dependent work blocked and records the next repair action.
    let failed = fx
        .service
        .record_adaptation_failure(
            &worker,
            &order,
            &change.id,
            RecordAdaptationFailureRequest {
                summary: "Simulated PostgreSQL migration test failed on legacy rows".into(),
                next_repair:
                    "Handle legacy SQLite rows in the migration adapter and rerun both suites"
                        .into(),
                evidence_refs: vec!["simulated:failed-postgres-migration-test".into()],
            },
            1_900_100_083,
        )
        .unwrap();
    assert_eq!(
        failed.adaptation.as_ref().unwrap().status,
        AdaptationStatus::Failed
    );
    assert_eq!(task_state(&fx, &mailbox_task), TaskState::Blocked);
    assert!(
        failed.adaptation.as_ref().unwrap().failures[0]
            .next_repair
            .contains("legacy SQLite rows")
    );
    // Retry: tests updated again (failure preserved), implement, validate compatibility/migrations.
    let retested = fx
        .service
        .record_adaptation_tests(
            &worker,
            &order,
            &change.id,
            RecordAdaptationTestsRequest {
                summary: "Added legacy-row regression case for both storage backends".into(),
                test_refs: vec!["tests/storage_legacy_rows".into()],
            },
            1_900_100_084,
        )
        .unwrap();
    assert_eq!(
        retested.adaptation.as_ref().unwrap().status,
        AdaptationStatus::TestsUpdated
    );
    assert_eq!(retested.adaptation.as_ref().unwrap().failures.len(), 1);
    fx.service
        .record_adaptation_implementation(
            &worker,
            &order,
            &change.id,
            RecordAdaptationImplementationRequest {
                summary: "Legacy-row migration adapter implemented".into(),
                artifact_paths: vec!["storage/migration.rs".into()],
            },
            1_900_100_085,
        )
        .unwrap();
    let compatible_adapt = fx
        .service
        .record_adaptation_compatibility(
            &worker,
            &order,
            &change.id,
            RecordAdaptationCompatibilityRequest {
                summary: "Compatibility and migration/rollback validated for existing SQLite data"
                    .into(),
                verification_refs: vec![
                    "migration: legacy rows preserved".into(),
                    "rollback: SQLite remains the default".into(),
                ],
            },
            1_900_100_086,
        )
        .unwrap();
    assert_eq!(
        compatible_adapt.adaptation.as_ref().unwrap().status,
        AdaptationStatus::CompatibilityValidated
    );
    assert_eq!(task_state(&fx, &mailbox_task), TaskState::Blocked);
    // Verification for both backends is simulated in this fixture; no real PostgreSQL service is
    // used, and the kind/refs make that distinction explicit in status, evidence and handoff.
    let verified = fx
        .service
        .record_adaptation_verification(
            &worker,
            &order,
            &change.id,
            RecordAdaptationVerificationRequest {
                summary: "Revised storage contract verified for SQLite and PostgreSQL (simulated backend suite)".into(),
                kind: "simulated_backend_test".into(),
                tests_passed: vec![
                    "simulated:sqlite-storage-regression-suite: pass".into(),
                    "simulated:postgresql-storage-regression-suite: pass".into(),
                ],
                verification_refs: vec!["simulated:both-backends-evidence".into()],
            },
            1_900_100_087,
        )
        .unwrap();
    let verified_adapt = verified.adaptation.as_ref().unwrap();
    assert_eq!(verified_adapt.status, AdaptationStatus::Completed);
    assert_eq!(verified.stage, ChangeLifecycleStage::Completed);
    let verification = verified_adapt.verification.as_ref().unwrap();
    assert_eq!(verification.assignment_revision, 2);
    assert_eq!(verification.kind, "simulated_backend_test");
    assert_eq!(task_state(&fx, &mailbox_task), TaskState::Ready);
    assert_eq!(task_state(&fx, &docs_task), TaskState::Running);
    assert!(
        verified
            .blocked_tasks
            .iter()
            .any(|blocked| blocked.task_id == mailbox_task && blocked.resumed_at.is_some())
    );

    // Documents: optional ImpactAnalysis/TestPlan/ChangeLog created explicitly, synchronized, and
    // consistent with r2, preserved evidence, adaptation verification and resumed mailbox work.
    for key in ["impact_analysis", "change_log"] {
        fx.service
            .create_document(&requester, &order, key, None, 1_900_100_090)
            .unwrap();
    }
    fx.service
        .sync_documents(&requester, &order, 1_900_100_091)
        .unwrap();
    let status_doc = fx
        .service
        .read_document(
            &requester,
            &order,
            "implementation_status",
            None,
            1_900_100_092,
        )
        .unwrap();
    let status_text = status_doc.content;
    assert!(status_text.contains("Accepted assignment revision:** r2"));
    assert!(status_text.contains(&change.id));
    assert!(status_text.contains(&adaptation.id));
    assert!(status_text.contains(&storage_task));
    assert!(status_text.contains(&mailbox_task));
    assert!(status_text.contains("simulated_backend_test"));
    assert!(status_text.contains("verification"));
    assert!(status_text.contains("simulated:postgresql-storage-regression-suite: pass"));
    assert!(status_text.contains("compatible for r2"));
    assert!(status_text.contains("Historical failed adaptation attempt"));
    let impact_doc = fx
        .service
        .read_document(&requester, &order, "impact_analysis", None, 1_900_100_093)
        .unwrap();
    assert!(impact_doc.content.contains("PostgreSQL"));
    assert!(impact_doc.content.contains("storage/sqlite.rs"));
    assert!(impact_doc.content.contains(&mailbox_task));
    assert!(
        impact_doc
            .content
            .contains("historical evidence preserved: yes")
    );
    assert!(impact_doc.content.contains("not estimated"));
    let test_plan_doc = fx
        .service
        .read_document(&requester, &order, "test_plan", None, 1_900_100_094)
        .unwrap();
    assert!(test_plan_doc.content.contains("tests/storage_legacy_rows"));
    assert!(
        test_plan_doc
            .content
            .contains("simulated:postgresql-storage-regression-suite: pass")
    );
    assert!(test_plan_doc.content.contains(&sqlite_evidence));
    let change_log_doc = fx
        .service
        .read_document(&requester, &order, "change_log", None, 1_900_100_095)
        .unwrap();
    assert!(change_log_doc.content.contains(&change.id));
    assert!(change_log_doc.content.contains("completed"));
    assert!(change_log_doc.content.contains("r2"));
    let handoff_doc = fx
        .service
        .read_document(
            &requester,
            &order,
            "development_handoff",
            None,
            1_900_100_096,
        )
        .unwrap();
    assert!(
        handoff_doc
            .content
            .contains("Accepted assignment revision:** r2")
    );
    assert!(handoff_doc.content.contains(&change.id));
    assert!(handoff_doc.content.contains("verified r2"));
    assert!(handoff_doc.content.contains(&mailbox_task));
    assert!(handoff_doc.content.contains("resumed"));
    let assignment_doc = fx
        .service
        .read_document(&requester, &order, "assignment", None, 1_900_100_097)
        .unwrap();
    assert!(
        assignment_doc
            .content
            .contains("PostgreSQL support alongside SQLite")
    );
    assert!(
        assignment_doc
            .content
            .contains("Accepted assignment revision:** r2")
    );
    // Export carries provenance, compatibility, dependency and artifact revision attribution.
    let export = fx
        .service
        .export_order(&requester, &order, 1_900_100_098)
        .unwrap();
    assert!(
        export
            .evidence_provenance
            .iter()
            .any(|record| record.evidence_id == sqlite_evidence
                && record.origin_assignment_revision == 1)
    );
    assert!(
        export
            .evidence_compatibilities
            .iter()
            .any(|record| record.evidence_id == sqlite_evidence
                && record.target_assignment_revision == 2
                && record.compatible)
    );
    assert!(
        export
            .task_dependencies
            .iter()
            .any(|dep| dep.task_id == mailbox_task && dep.depends_on_task_id == storage_task)
    );
    assert!(
        export
            .artifact_revisions
            .iter()
            .any(|rev| rev.path == "storage/sqlite.rs"
                && rev.assignment_revision == 1
                && rev.origin_task_id.as_deref() == Some(storage_task.as_str()))
    );
    let export_text = serde_json::to_string(&export).unwrap();
    assert!(export_text.contains("excludes"));
    assert!(!export_text.contains("RESIDENTIAL_PRIVATE_SECRET"));
}

struct StorageDependencySetup {
    order: String,
    requester: OrderActor,
    worker: OrderActor,
    storage_task: String,
    mailbox_task: String,
    docs_task: String,
    sqlite_evidence: String,
}

fn setup_storage_dependency(fx: &Fixture, base: i64) -> StorageDependencySetup {
    let owner = fx.owner();
    let requester = fx.external("customer.alpha");
    let worker = fx.external("agent.worker");
    let order = fx.create_order(
        "customer.alpha",
        "Build SQLite storage",
        "Implement and verify SQLite storage for the order workspace.",
        base,
    );
    fx.service.activate_order(&owner, &order, base + 1).unwrap();
    fx.invite(&order, "agent.worker", OrderRole::Worker, base + 2);
    let storage_task = fx.submit_task(
        &worker,
        &order,
        "Implement SQLite storage layer",
        "Create the initial SQLite persistence layer and storage tests.",
        Some("agent.worker"),
        base + 3,
    );
    start_running(fx, &worker, &order, &storage_task, base + 4);
    fx.service
        .write_task_artifact(
            &worker,
            &order,
            &storage_task,
            WriteArtifactRequest {
                path: "storage/sqlite.rs".into(),
                content: "// SQLite storage backend and interface\n".into(),
                expected_revision: 0,
                summary: Some("SQLite storage implementation".into()),
            },
            base + 10,
        )
        .unwrap();
    let (sqlite_evidence, _) = complete_with_evidence(
        fx,
        &worker,
        &order,
        &storage_task,
        "SQLite storage tests",
        base + 20,
    );
    let mailbox_task = fx.submit_task(
        &worker,
        &order,
        "Implement mailbox interface",
        "Build mailbox screens and message adapters.",
        Some("agent.worker"),
        base + 30,
    );
    let docs_task = fx.submit_task(
        &worker,
        &order,
        "Prepare release checklist",
        "Draft user documentation checklist and glossary.",
        Some("agent.worker"),
        base + 31,
    );
    start_running(fx, &worker, &order, &mailbox_task, base + 32);
    start_running(fx, &worker, &order, &docs_task, base + 34);
    fx.service
        .add_task_dependency(
            &worker,
            &order,
            AddTaskDependencyRequest {
                task_id: mailbox_task.clone(),
                depends_on_task_id: storage_task.clone(),
            },
            base + 36,
        )
        .unwrap();
    StorageDependencySetup {
        order,
        requester,
        worker,
        storage_task,
        mailbox_task,
        docs_task,
        sqlite_evidence,
    }
}

fn postgres_change() -> AssignmentChangeRequest {
    AssignmentChangeRequest {
        title: "Add PostgreSQL alongside SQLite".into(),
        description: "Support PostgreSQL as an additional storage backend.".into(),
        assignment: "Implement PostgreSQL support alongside SQLite storage, including migrations."
            .into(),
        reason: "The requester also needs PostgreSQL storage.".into(),
        acceptance_criteria: Some(vec!["SQLite and PostgreSQL storage tests pass".into()]),
    }
}

fn assert_unauthorized(error: OrderError, expected_code: &str) {
    assert_eq!(error.code(), expected_code, "unexpected error: {error}");
}

#[test]
fn delivery_cursors_duplicate_replay_late_join_revocation_and_comment_without_replanning() {
    let fx = Fixture::new();
    let owner = fx.owner();
    let requester = fx.external("customer.alpha");
    let worker = fx.external("agent.worker");
    let sleeper = fx.external("agent.sleepy");
    let order = fx.create_order(
        "customer.alpha",
        "Quiet order",
        "Keep things steady.",
        1_900_200_000,
    );
    fx.service
        .activate_order(&owner, &order, 1_900_200_001)
        .unwrap();
    fx.invite(&order, "agent.worker", OrderRole::Worker, 1_900_200_002);
    fx.invite(&order, "agent.sleepy", OrderRole::Observer, 1_900_200_003);

    // Comment alone is an intervention event; it never creates a revision/task or wakes inference.
    let before = fx.service.get_order(&requester, &order).unwrap();
    let before_events = fx
        .service
        .events(
            &requester,
            &order,
            &OrderEventQuery {
                after_seq: 0,
                limit: Some(200),
            },
        )
        .unwrap()
        .events
        .len();
    let comment = fx
        .service
        .add_comment(
            &worker,
            &order,
            AddCommentRequest {
                artifact_id: None,
                artifact_path: None,
                artifact_revision: None,
                line: None,
                column: None,
                body: "Observation only: keep the wording concise.".into(),
            },
            1_900_200_010,
        )
        .unwrap();
    let after = fx.service.get_order(&requester, &order).unwrap();
    assert_eq!(after.order.current_assignment_revision, 1);
    assert_eq!(after.revisions.len(), before.revisions.len());
    assert!(after.change_requests.is_empty());
    assert_eq!(after.tasks.len(), before.tasks.len());
    assert_eq!(after.task_links.len(), before.task_links.len());
    let after_events = fx
        .service
        .events(
            &requester,
            &order,
            &OrderEventQuery {
                after_seq: 0,
                limit: Some(200),
            },
        )
        .unwrap()
        .events;
    assert_eq!(after_events.len(), before_events + 1);
    let last = after_events.last().unwrap();
    assert_eq!(last.kind, "comment_added");
    assert_eq!(last.scope.as_deref(), Some("comment"));
    assert!(
        !serde_json::to_string(&after_events)
            .unwrap()
            .contains("\"automatic_inference\":true")
    );
    let _ = comment;

    // Sleeping observer fetches and receives events; delivery is durable and distinct from ack.
    let before_delivery = fx.service.event_delivery_status(&sleeper, &order).unwrap();
    assert_eq!(before_delivery.my_delivered_seq, 0);
    let page1 = fx
        .service
        .deliver_events(&sleeper, &order, 0, Some(200), 1_900_200_011)
        .unwrap();
    assert_eq!(page1.acknowledged_seq, 0);
    assert!(page1.delivered_seq > 0);
    assert_eq!(page1.events.last().unwrap().id, last.id);
    let status = fx.service.event_delivery_status(&sleeper, &order).unwrap();
    assert_eq!(status.my_delivered_seq, page1.delivered_seq);
    assert_eq!(status.my_acknowledged_seq, 0);
    // Duplicate delivery replays same event identities/sequences with no duplicates.
    let page2 = fx
        .service
        .deliver_events(&sleeper, &order, 0, Some(200), 1_900_200_012)
        .unwrap();
    assert_eq!(
        page1
            .events
            .iter()
            .map(|e| (&e.id, e.seq))
            .collect::<Vec<_>>(),
        page2
            .events
            .iter()
            .map(|e| (&e.id, e.seq))
            .collect::<Vec<_>>()
    );
    assert_eq!(page2.delivered_seq, page1.delivered_seq);
    // Explicit acknowledgement is a separate cursor.
    let acked = fx
        .service
        .acknowledge_events(&sleeper, &order, page1.next_cursor, 1_900_200_013)
        .unwrap();
    assert_eq!(acked, page1.next_cursor);
    let status2 = fx.service.event_delivery_status(&sleeper, &order).unwrap();
    assert_eq!(status2.my_acknowledged_seq, acked);
    assert_eq!(status2.my_delivered_seq, page1.delivered_seq);
    // mark delivered is idempotent/monotonic.
    let marked = fx
        .service
        .mark_events_delivered(&sleeper, &order, 1, 1_900_200_014)
        .unwrap();
    assert!(marked >= 1);
    let lower = fx
        .service
        .mark_events_delivered(&sleeper, &order, 0, 1_900_200_015)
        .unwrap();
    assert_eq!(lower, marked);
    // New event while worker is offline; catch-up from delivered cursor sees only new event.
    fx.service
        .request_assignment_change(
            &requester,
            &order,
            AssignmentChangeRequest {
                title: "Translate glossary".into(),
                description: "Add glossary translation notes.".into(),
                assignment: "Translate the glossary notes.".into(),
                reason: "Translation help".into(),
                acceptance_criteria: None,
            },
            1_900_200_020,
        )
        .unwrap();
    let caught = fx
        .service
        .deliver_events(&sleeper, &order, page1.next_cursor, Some(50), 1_900_200_021)
        .unwrap();
    assert!(
        caught
            .events
            .iter()
            .any(|event| event.kind == "change_requested")
    );
    assert!(
        caught
            .events
            .iter()
            .all(|event| event.seq > page1.next_cursor)
    );
    // Snapshot recovery provides latest cursor/revision and allows fetch after snapshot cursor.
    let snapshot = fx.service.get_order(&sleeper, &order).unwrap();
    assert_eq!(snapshot.latest_event_seq, caught.latest_event_seq);
    assert_eq!(snapshot.order.record_revision, caught.order_revision);
    let tail = fx
        .service
        .deliver_events(
            &sleeper,
            &order,
            caught.snapshot_cursor,
            Some(20),
            1_900_200_022,
        )
        .unwrap();
    assert!(tail.events.is_empty());
    // Revocation while events are pending: removed participant cannot deliver/ack/read/status.
    fx.service
        .remove_participant(&owner, &order, "agent.worker", 1_900_200_030)
        .unwrap();
    let pending_before = fx
        .service
        .get_order(&owner, &order)
        .unwrap()
        .latest_event_seq;
    for result in [
        fx.service
            .deliver_events(&worker, &order, 0, Some(20), 1_900_200_031)
            .map(|_| ()),
        fx.service
            .events(
                &worker,
                &order,
                &OrderEventQuery {
                    after_seq: 0,
                    limit: Some(20),
                },
            )
            .map(|_| ()),
        fx.service
            .event_delivery_status(&worker, &order)
            .map(|_| ()),
        fx.service
            .acknowledge_events(&worker, &order, pending_before, 1_900_200_032)
            .map(|_| ()),
    ] {
        assert_unauthorized(result.unwrap_err(), "order_not_found");
    }
    // Participant joining after an intervention can inspect the appropriate history.
    fx.invite(&order, "agent.late", OrderRole::Worker, 1_900_200_040);
    let late = fx.external("agent.late");
    let history = fx
        .service
        .deliver_events(&late, &order, 0, Some(200), 1_900_200_041)
        .unwrap();
    assert!(
        history
            .events
            .iter()
            .any(|event| event.kind == "change_requested")
    );
    assert!(
        history
            .events
            .iter()
            .any(|event| event.kind == "comment_added")
    );
    let late_status = fx.service.event_delivery_status(&late, &order).unwrap();
    assert!(
        late_status
            .participants
            .iter()
            .all(|row| row.principal_id != "agent.worker")
    );
    assert!(
        late_status
            .participants
            .iter()
            .any(|row| row.principal_id == "agent.late")
    );
}

#[test]
fn simultaneous_changes_stale_acceptance_withdrawal_and_rejection_restore_work() {
    let fx = Fixture::new();
    let owner = fx.owner();
    let requester = fx.external("customer.alpha");
    let worker = fx.external("agent.worker");
    let order = fx.create_order(
        "customer.alpha",
        "Storage task",
        "Implement SQLite storage.",
        1_900_300_000,
    );
    fx.service
        .activate_order(&owner, &order, 1_900_300_001)
        .unwrap();
    fx.invite(&order, "agent.worker", OrderRole::Worker, 1_900_300_002);
    // An unfinished directly affected task is paused for a proposal and restored on rejection.
    let storage_task = fx.submit_task(
        &worker,
        &order,
        "SQLite storage implementation",
        "Implement SQLite persistence.",
        Some("agent.worker"),
        1_900_300_003,
    );
    start_running(&fx, &worker, &order, &storage_task, 1_900_300_004);
    let rejected_proposal = fx
        .service
        .request_assignment_change(
            &worker,
            &order,
            AssignmentChangeRequest {
                title: "Switch storage engine".into(),
                description: "Replace SQLite storage with another engine.".into(),
                assignment: "Replace SQLite storage with another engine.".into(),
                reason: "Experiment".into(),
                acceptance_criteria: None,
            },
            1_900_300_010,
        )
        .unwrap();
    assert_eq!(task_state(&fx, &storage_task), TaskState::Blocked);
    assert_eq!(rejected_proposal.stage, ChangeLifecycleStage::ImpactReady);
    let rejected = fx
        .service
        .reject_assignment_change(
            &owner,
            &order,
            &rejected_proposal.id,
            Some("not agreed".into()),
            1_900_300_011,
        )
        .unwrap();
    assert_eq!(rejected.status, ChangeRequestStatus::Rejected);
    assert_eq!(rejected.stage, ChangeLifecycleStage::Rejected);
    assert_eq!(task_state(&fx, &storage_task), TaskState::Ready);
    assert_eq!(
        fx.service
            .get_order(&owner, &order)
            .unwrap()
            .order
            .current_assignment_revision,
        1
    );

    // Withdrawal by the proposer restores work and prevents later acceptance.
    let withdrawn_proposal = fx
        .service
        .request_assignment_change(
            &worker,
            &order,
            AssignmentChangeRequest {
                title: "Add PostgreSQL".into(),
                description: "PostgreSQL storage support.".into(),
                assignment: "Implement PostgreSQL storage.".into(),
                reason: "Maybe later".into(),
                acceptance_criteria: None,
            },
            1_900_300_020,
        )
        .unwrap();
    assert_eq!(task_state(&fx, &storage_task), TaskState::Blocked);
    let withdrawn = fx
        .service
        .withdraw_assignment_change(
            &worker,
            &order,
            &withdrawn_proposal.id,
            Some("withdrawn".into()),
            1_900_300_021,
        )
        .unwrap();
    assert_eq!(withdrawn.status, ChangeRequestStatus::Withdrawn);
    assert_eq!(task_state(&fx, &storage_task), TaskState::Ready);
    assert_eq!(
        fx.service
            .accept_assignment_change(&requester, &order, &withdrawn.id, None, 1_900_300_022)
            .unwrap_err()
            .code(),
        "order_change_request_decided"
    );

    // Two simultaneous proposals against r1: the first accepted makes the second stale.
    let first = fx
        .service
        .request_assignment_change(
            &requester,
            &order,
            AssignmentChangeRequest {
                title: "Add glossary".into(),
                description: "Add glossary appendix.".into(),
                assignment: "Translate and add glossary.".into(),
                reason: "Glossary".into(),
                acceptance_criteria: None,
            },
            1_900_300_030,
        )
        .unwrap();
    let second = fx
        .service
        .request_assignment_change(
            &worker,
            &order,
            // This proposal does not match the storage task so it does not affect task gating.
            AssignmentChangeRequest {
                title: "Add summary".into(),
                description: "Add a short summary.".into(),
                assignment: "Add a summary paragraph.".into(),
                reason: "Summary".into(),
                acceptance_criteria: None,
            },
            1_900_300_031,
        )
        .unwrap();
    let snapshot = fx.service.get_order(&requester, &order).unwrap();
    let accepted = fx
        .service
        .accept_assignment_change(
            &requester,
            &order,
            &first.id,
            Some(snapshot.order.record_revision),
            1_900_300_032,
        )
        .unwrap();
    assert_eq!(accepted.order.current_assignment_revision, 2);
    assert_eq!(
        fx.service
            .accept_assignment_change(&requester, &order, &second.id, None, 1_900_300_033)
            .unwrap_err()
            .code(),
        "order_change_request_stale"
    );
    // Stale expected order revision is refused before changing anything.
    let third = fx
        .service
        .request_assignment_change(
            &worker,
            &order,
            AssignmentChangeRequest {
                title: "Third change".into(),
                description: "".into(),
                assignment: "Add third change.".into(),
                reason: "Third".into(),
                acceptance_criteria: None,
            },
            1_900_300_040,
        )
        .unwrap();
    assert_eq!(
        fx.service
            .accept_assignment_change(
                &requester,
                &order,
                &third.id,
                Some(snapshot.order.record_revision),
                1_900_300_041
            )
            .unwrap_err()
            .code(),
        "order_revision_conflict"
    );
}

#[test]
fn restart_during_impact_and_adaptation_and_handoff_to_replacement_participant() {
    let fx = Fixture::new();
    let owner = fx.owner();
    let setup = setup_storage_dependency(&fx, 1_900_400_000);
    let change = fx
        .service
        .request_assignment_change(
            &setup.requester,
            &setup.order,
            postgres_change(),
            1_900_400_100,
        )
        .unwrap();
    assert_eq!(task_state(&fx, &setup.mailbox_task), TaskState::Blocked);
    // "Restart" immediately after impact assessment: reopen the profile store/service.
    drop(fx.service.clone());
    let restarted = fx.reopen();
    let detail = restarted.get_order(&setup.requester, &setup.order).unwrap();
    let persisted = detail
        .change_requests
        .iter()
        .find(|c| c.id == change.id)
        .unwrap();
    assert!(persisted.impact.is_some());
    assert_eq!(persisted.stage, ChangeLifecycleStage::ImpactReady);
    assert_eq!(task_state(&fx, &setup.mailbox_task), TaskState::Blocked);
    let accepted = restarted
        .accept_assignment_change(
            &setup.requester,
            &setup.order,
            &change.id,
            Some(detail.order.record_revision),
            1_900_400_101,
        )
        .unwrap();
    assert_eq!(accepted.order.current_assignment_revision, 2);
    restarted
        .record_adaptation_tests(
            &setup.worker,
            &setup.order,
            &change.id,
            RecordAdaptationTestsRequest {
                summary: "Tests updated before implementation".into(),
                test_refs: vec!["tests/storage_both_backends".into()],
            },
            1_900_400_102,
        )
        .unwrap();
    // Restart during adaptation, after tests are recorded.
    let restarted2 = fx.reopen();
    let mid = restarted2.get_order(&setup.worker, &setup.order).unwrap();
    let mid_change = mid
        .change_requests
        .iter()
        .find(|c| c.id == change.id)
        .unwrap();
    assert_eq!(
        mid_change.adaptation.as_ref().unwrap().status,
        AdaptationStatus::TestsUpdated
    );
    // Replace the original worker with a fresh replacement while adaptation is in flight.
    restarted2
        .invite_participant(
            &owner,
            &setup.order,
            InviteParticipantRequest {
                principal_id: "agent.replacement".into(),
                role: OrderRole::Worker,
                capabilities: None,
            },
            1_900_400_103,
        )
        .unwrap();
    let replacement = fx.external("agent.replacement");
    let replacement_history = restarted2
        .deliver_events(&replacement, &setup.order, 0, Some(200), 1_900_400_104)
        .unwrap();
    assert!(
        replacement_history
            .events
            .iter()
            .any(|e| e.kind == "change_requested")
    );
    assert!(
        replacement_history
            .events
            .iter()
            .any(|e| e.kind == "change_impact_ready")
    );
    let handoff = restarted2
        .handoff(
            &owner,
            &setup.order,
            "agent.replacement",
            "Continue adaptation verification from shared drawer and handoff.".into(),
            Some("Complete adaptation verification and resume mailbox.".into()),
            1_900_400_105,
        )
        .unwrap();
    assert_eq!(handoff.kind, OrderCheckpointKind::Handoff);
    // Original worker removed; replacement continues and completes verification.
    restarted2
        .remove_participant(&owner, &setup.order, "agent.worker", 1_900_400_106)
        .unwrap();
    assert_unauthorized(
        restarted2
            .get_order(&setup.worker, &setup.order)
            .unwrap_err(),
        "order_not_found",
    );
    restarted2
        .record_adaptation_implementation(
            &replacement,
            &setup.order,
            &change.id,
            RecordAdaptationImplementationRequest {
                summary: "Storage contract adapted by replacement".into(),
                artifact_paths: vec!["storage/sqlite.rs".into()],
            },
            1_900_400_107,
        )
        .unwrap();
    restarted2
        .record_adaptation_compatibility(
            &replacement,
            &setup.order,
            &change.id,
            RecordAdaptationCompatibilityRequest {
                summary: "Compatibility and migration reviewed".into(),
                verification_refs: vec!["migration: documented".into()],
            },
            1_900_400_108,
        )
        .unwrap();
    restarted2
        .record_adaptation_verification(
            &replacement,
            &setup.order,
            &change.id,
            RecordAdaptationVerificationRequest {
                summary: "Replacement verified both simulated backends".into(),
                kind: "simulated_backend_test".into(),
                tests_passed: vec![
                    "simulated:sqlite: pass".into(),
                    "simulated:postgres: pass".into(),
                ],
                verification_refs: vec!["simulated:replacement-evidence".into()],
            },
            1_900_400_109,
        )
        .unwrap();
    restarted2
        .sync_documents(&replacement, &setup.order, 1_900_400_110)
        .unwrap();
    let handoff_doc = restarted2
        .read_document(
            &replacement,
            &setup.order,
            "development_handoff",
            None,
            1_900_400_111,
        )
        .unwrap();
    assert!(handoff_doc.content.contains(&handoff.id));
    assert!(handoff_doc.content.contains(&change.id));
    assert!(handoff_doc.content.contains("agent.replacement"));
    assert!(handoff_doc.content.contains("verified r2"));
    let status_doc = restarted2
        .read_document(
            &replacement,
            &setup.order,
            "implementation_status",
            None,
            1_900_400_112,
        )
        .unwrap();
    assert!(
        status_doc
            .content
            .contains("Accepted assignment revision:** r2")
    );
    assert!(status_doc.content.contains("simulated:postgres: pass"));
    assert_eq!(task_state(&fx, &setup.mailbox_task), TaskState::Ready);
    assert_eq!(task_state(&fx, &setup.docs_task), TaskState::Running);
    // Replacement can read preserved historical SQLite evidence without private worker memory.
    assert!(
        restarted2
            .read_document(
                &replacement,
                &setup.order,
                "implementation_status",
                None,
                1_900_400_113
            )
            .unwrap()
            .content
            .contains(&setup.sqlite_evidence)
    );
}

#[test]
fn concurrent_evidence_recording_with_assignment_change_keeps_consistent_provenance() {
    use std::sync::{Arc, Barrier};
    for round in 0..5i64 {
        let fx = Fixture::new();
        let owner = fx.owner();
        let requester = fx.external("customer.alpha");
        let worker = fx.external("agent.worker");
        let base = 1_900_500_000 + round * 1000;
        let order = fx.create_order(
            "customer.alpha",
            "Storage task",
            "Implement SQLite storage.",
            base,
        );
        fx.service.activate_order(&owner, &order, base + 1).unwrap();
        fx.invite(&order, "agent.worker", OrderRole::Worker, base + 2);
        let task = fx.submit_task(
            &worker,
            &order,
            "SQLite persistence",
            "Implement SQLite persistence layer.",
            Some("agent.worker"),
            base + 3,
        );
        start_running(&fx, &worker, &order, &task, base + 4);
        let change = fx
            .service
            .request_assignment_change(
                &requester,
                &order,
                AssignmentChangeRequest {
                    title: "Translate glossary".into(),
                    description: "Add glossary translation.".into(),
                    assignment: "Translate the glossary appendix.".into(),
                    reason: "Glossary translation".into(),
                    acceptance_criteria: None,
                },
                base + 10,
            )
            .unwrap();
        let service_a = fx.service.clone();
        let service_b = fx.service.clone();
        let barrier = Arc::new(Barrier::new(2));
        let order_a = order.clone();
        let order_b = order.clone();
        let task_a = task.clone();
        let worker_a = worker.clone();
        let change_b = change.id.clone();
        let barrier_a = barrier.clone();
        let barrier_b = barrier.clone();
        let handle_a = std::thread::spawn(move || {
            barrier_a.wait();
            service_a.record_task_evidence(
                &worker_a,
                &order_a,
                &task_a,
                RecordTaskEvidenceRequest {
                    kind: "test_output".into(),
                    label: "Concurrent SQLite evidence".into(),
                    summary: Some("storage suite passed".into()),
                    location_ref: None,
                    digest: None,
                    size_bytes: None,
                },
                base + 11,
            )
        });
        let handle_b = std::thread::spawn(move || {
            barrier_b.wait();
            service_b.accept_assignment_change(
                &OrderActor::owner(),
                &order_b,
                &change_b,
                None,
                base + 12,
            )
        });
        let receipt = handle_a.join().unwrap().unwrap();
        let accepted = handle_b.join().unwrap().unwrap();
        assert_eq!(accepted.order.current_assignment_revision, 2);
        assert_eq!(receipt.origin_assignment_revision, 1);
        assert!(
            receipt.received_assignment_revision == 1 || receipt.received_assignment_revision == 2
        );
        let detail = fx.service.get_order(&worker, &order).unwrap();
        let provenance = detail
            .evidence_provenance
            .iter()
            .find(|record| record.evidence_id == receipt.evidence.id)
            .unwrap();
        assert_eq!(provenance.origin_assignment_revision, 1);
        assert_eq!(
            provenance.received_assignment_revision,
            receipt.received_assignment_revision
        );
        assert!(provenance.verify_digest());
        let page = fx
            .service
            .events(
                &worker,
                &order,
                &OrderEventQuery {
                    after_seq: 0,
                    limit: Some(200),
                },
            )
            .unwrap();
        let event = page
            .events
            .iter()
            .find(|event| event.kind == "task_evidence_recorded")
            .unwrap();
        assert_eq!(event.assignment_revision, 1);
        assert_eq!(event.detail["origin_assignment_revision"], 1);
        assert_eq!(
            event.detail["received_assignment_revision"],
            receipt.received_assignment_revision
        );
        assert_eq!(
            event.detail["requires_compatibility_review"],
            receipt.received_assignment_revision != 1
        );
    }
}

#[test]
fn delayed_old_task_artifact_keeps_origin_revision_and_is_not_current_verification() {
    let fx = Fixture::new();
    let setup = setup_storage_dependency(&fx, 1_900_600_000);
    let change = fx
        .service
        .request_assignment_change(
            &setup.requester,
            &setup.order,
            postgres_change(),
            1_900_600_100,
        )
        .unwrap();
    let detail = fx
        .service
        .get_order(&setup.requester, &setup.order)
        .unwrap();
    fx.service
        .accept_assignment_change(
            &setup.requester,
            &setup.order,
            &change.id,
            Some(detail.order.record_revision),
            1_900_600_101,
        )
        .unwrap();
    // The completed storage task (origin r1) publishes another artifact after r2 became active.
    let receipt = fx
        .service
        .write_task_artifact(
            &setup.worker,
            &setup.order,
            &setup.storage_task,
            WriteArtifactRequest {
                path: "storage/late-sqlite-note.txt".into(),
                content: "Late note from original storage work\n".into(),
                expected_revision: 0,
                summary: Some("late artifact from rev-1 task".into()),
            },
            1_900_600_102,
        )
        .unwrap();
    assert_eq!(receipt.revision.assignment_revision, 2);
    assert_eq!(
        receipt.revision.origin_task_id.as_deref(),
        Some(setup.storage_task.as_str())
    );
    assert_eq!(receipt.revision.origin_assignment_revision, 1);
    let export = fx
        .service
        .export_order(&setup.requester, &setup.order, 1_900_600_103)
        .unwrap();
    let stored = export
        .artifact_revisions
        .iter()
        .find(|revision| revision.path == "storage/late-sqlite-note.txt")
        .unwrap();
    assert_eq!(stored.assignment_revision, 2);
    assert_eq!(stored.origin_assignment_revision, 1);
    assert_eq!(
        stored.origin_task_id.as_deref(),
        Some(setup.storage_task.as_str())
    );
    let page = fx
        .service
        .events(
            &setup.requester,
            &setup.order,
            &OrderEventQuery {
                after_seq: 0,
                limit: Some(200),
            },
        )
        .unwrap();
    let event = page
        .events
        .iter()
        .rev()
        .find(|event| {
            event.kind == "artifact_created"
                && event.detail["path"] == "storage/late-sqlite-note.txt"
        })
        .unwrap();
    assert_eq!(event.assignment_revision, 1);
    assert_eq!(event.detail["assignment_revision"], 2);
    assert_eq!(event.detail["origin_assignment_revision"], 1);
    // Evidence recorded before change remains preserved with origin r1; the new artifact did not
    // create a compatibility assessment for r2.
    let detail2 = fx
        .service
        .get_order(&setup.requester, &setup.order)
        .unwrap();
    let prov = detail2
        .evidence_provenance
        .iter()
        .find(|record| record.evidence_id == setup.sqlite_evidence)
        .unwrap();
    assert_eq!(prov.origin_assignment_revision, 1);
    assert!(detail2.evidence_compatibilities.is_empty());
}

#[test]
fn two_customers_sharing_a_worker_keep_order_events_impact_and_documents_isolated() {
    let fx = Fixture::new();
    let owner = fx.owner();
    let worker = fx.external("agent.worker");
    let alpha = fx.external("customer.alpha");
    let beta = fx.external("customer.beta");
    let a = setup_storage_dependency(&fx, 1_900_700_000);
    let b_order = fx.create_order(
        "customer.beta",
        "Beta translation",
        "Translate beta handbook.",
        1_900_700_200,
    );
    fx.service
        .activate_order(&owner, &b_order, 1_900_700_201)
        .unwrap();
    fx.invite(&b_order, "agent.worker", OrderRole::Worker, 1_900_700_202);
    let b_task = fx.submit_task(
        &worker,
        &b_order,
        "Translate beta handbook",
        "Produce beta translation.",
        Some("agent.worker"),
        1_900_700_203,
    );
    let a_change = fx
        .service
        .request_assignment_change(&a.requester, &a.order, postgres_change(), 1_900_700_210)
        .unwrap();
    let a_detail = fx.service.get_order(&a.requester, &a.order).unwrap();
    fx.service
        .accept_assignment_change(
            &a.requester,
            &a.order,
            &a_change.id,
            Some(a_detail.order.record_revision),
            1_900_700_211,
        )
        .unwrap();
    // Beta order is untouched by alpha's change, impact, adaptation gate or documents.
    let b_detail = fx.service.get_order(&beta, &b_order).unwrap();
    assert_eq!(b_detail.order.current_assignment_revision, 1);
    assert!(b_detail.change_requests.is_empty());
    assert_eq!(task_state(&fx, &b_task), TaskState::Created);
    assert!(b_detail.task_dependencies.is_empty());
    assert!(b_detail.evidence_provenance.is_empty());
    let b_docs = fx.service.list_documents(&beta, &b_order).unwrap();
    assert!(
        b_docs
            .iter()
            .all(|doc| doc.template_version.unwrap_or(1) == 1)
    );
    let b_status = fx
        .service
        .read_document(
            &beta,
            &b_order,
            "implementation_status",
            None,
            1_900_700_212,
        )
        .unwrap();
    assert!(!b_status.content.contains(&a_change.id));
    assert!(!b_status.content.contains(&a.storage_task));
    assert!(!b_status.content.contains("PostgreSQL"));
    // Events/deliveries are per order; worker delivery in A does not advance B's cursor.
    let a_page = fx
        .service
        .deliver_events(&worker, &a.order, 0, Some(200), 1_900_700_220)
        .unwrap();
    assert!(
        a_page
            .events
            .iter()
            .any(|event| event.kind == "change_requested")
    );
    let b_status_delivery = fx.service.event_delivery_status(&worker, &b_order).unwrap();
    assert_eq!(b_status_delivery.my_delivered_seq, 0);
    assert!(b_status_delivery.latest_event_seq > 0);
    assert!(
        b_status_delivery
            .participants
            .iter()
            .any(|row| row.principal_id == "agent.worker" && row.delivered_seq == 0)
    );
    assert!(a_page.events.iter().all(|event| event.order_id == a.order));
    let b_page = fx
        .service
        .deliver_events(&worker, &b_order, 0, Some(200), 1_900_700_221)
        .unwrap();
    assert!(b_page.events.iter().all(|event| event.order_id == b_order));
    assert!(
        b_page
            .events
            .iter()
            .all(|event| event.kind != "change_requested")
    );
    // Cross-customer access remains denied with no content.
    assert_unauthorized(
        fx.service.get_order(&beta, &a.order).unwrap_err(),
        "order_not_found",
    );
    assert_unauthorized(
        fx.service.get_order(&alpha, &b_order).unwrap_err(),
        "order_not_found",
    );
    assert_unauthorized(
        fx.service
            .impact_report(&beta, &a.order, &a_change.id)
            .unwrap_err(),
        "order_not_found",
    );
    assert_unauthorized(
        fx.service
            .read_document(
                &beta,
                &a.order,
                "implementation_status",
                None,
                1_900_700_222,
            )
            .unwrap_err(),
        "order_not_found",
    );
    // Cross-order task id cannot be used to write artifacts/dependencies in B.
    assert_eq!(
        fx.service
            .write_task_artifact(
                &worker,
                &b_order,
                &a.storage_task,
                WriteArtifactRequest {
                    path: "cross-order.txt".into(),
                    content: "must not appear".into(),
                    expected_revision: 0,
                    summary: None,
                },
                1_900_700_223,
            )
            .unwrap_err()
            .code(),
        "order_task_not_found"
    );
    let export_b = serde_json::to_string(
        &fx.service
            .export_order(&beta, &b_order, 1_900_700_224)
            .unwrap(),
    )
    .unwrap();
    assert!(!export_b.contains(&a.storage_task));
    assert!(!export_b.contains("PostgreSQL"));
    assert!(!export_b.contains(&a_change.id));
}

#[test]
fn empty_adaptation_set_is_justified_resumes_paused_work_and_keeps_independent_work_running() {
    let fx = Fixture::new();
    let owner = fx.owner();
    let requester = fx.external("customer.alpha");
    let worker = fx.external("agent.worker");
    let order = fx.create_order(
        "customer.alpha",
        "Translate handbook",
        "Translate the handbook into Czech.",
        1_900_800_000,
    );
    fx.service
        .activate_order(&owner, &order, 1_900_800_001)
        .unwrap();
    fx.invite(&order, "agent.worker", OrderRole::Worker, 1_900_800_002);
    let glossary_task = fx.submit_task(
        &worker,
        &order,
        "Translate glossary",
        "Translate glossary terms.",
        Some("agent.worker"),
        1_900_800_003,
    );
    let formatting_task = fx.submit_task(
        &worker,
        &order,
        "Check chapter layout",
        "Review headings and page numbering.",
        Some("agent.worker"),
        1_900_800_004,
    );
    start_running(&fx, &worker, &order, &glossary_task, 1_900_800_005);
    start_running(&fx, &worker, &order, &formatting_task, 1_900_800_007);
    // No completed work exists; proposal matches the unfinished glossary task directly.
    let change = fx
        .service
        .request_assignment_change(
            &requester,
            &order,
            AssignmentChangeRequest {
                title: "Translate glossary appendix".into(),
                description: "Add glossary translation notes.".into(),
                assignment: "Translate the handbook and glossary appendix.".into(),
                reason: "Appendix requested".into(),
                acceptance_criteria: None,
            },
            1_900_800_010,
        )
        .unwrap();
    let impact = change.impact.as_ref().unwrap();
    assert!(impact.empty_adaptation_set);
    assert!(impact.blocked_task_ids.contains(&glossary_task));
    assert!(!impact.blocked_task_ids.contains(&formatting_task));
    assert_eq!(task_state(&fx, &glossary_task), TaskState::Blocked);
    assert_eq!(task_state(&fx, &formatting_task), TaskState::Running);
    // Fenced evidence is rejected atomically: neither durable task evidence nor provenance is left.
    let blocked = fx
        .service
        .record_task_evidence(
            &worker,
            &order,
            &glossary_task,
            RecordTaskEvidenceRequest {
                kind: "test_output".into(),
                label: "Late blocked evidence".into(),
                summary: None,
                location_ref: None,
                digest: None,
                size_bytes: None,
            },
            1_900_800_009,
        )
        .unwrap_err();
    assert_eq!(blocked.code(), "order_task_blocked_pending_adaptation");
    assert_eq!(fx.store.count_evidence(&glossary_task).unwrap(), 0);
    let detail = fx.service.get_order(&requester, &order).unwrap();
    let accepted = fx
        .service
        .accept_assignment_change(
            &requester,
            &order,
            &change.id,
            Some(detail.order.record_revision),
            1_900_800_011,
        )
        .unwrap();
    let accepted_change = accepted
        .change_requests
        .iter()
        .find(|c| c.id == change.id)
        .unwrap();
    assert_eq!(accepted_change.status, ChangeRequestStatus::Accepted);
    assert_eq!(accepted_change.stage, ChangeLifecycleStage::Completed);
    let adaptation = accepted_change.adaptation.as_ref().unwrap();
    assert_eq!(adaptation.status, AdaptationStatus::Empty);
    assert!(
        adaptation
            .justification
            .as_deref()
            .unwrap()
            .contains("No completed work requires adaptation")
    );
    assert!(adaptation.items.is_empty());
    assert_eq!(task_state(&fx, &glossary_task), TaskState::Ready);
    assert_eq!(task_state(&fx, &formatting_task), TaskState::Running);
    // After the empty adaptation resumes the task, late evidence commits atomically with its
    // originating r1 provenance and the active r2 receipt revision.
    let late = fx
        .service
        .record_task_evidence(
            &worker,
            &order,
            &glossary_task,
            RecordTaskEvidenceRequest {
                kind: "test_output".into(),
                label: "Resumed task evidence".into(),
                summary: Some("glossary test passed".into()),
                location_ref: None,
                digest: None,
                size_bytes: None,
            },
            1_900_800_011,
        )
        .unwrap();
    assert_eq!(late.origin_assignment_revision, 1);
    assert_eq!(late.received_assignment_revision, 2);
    assert_eq!(fx.store.count_evidence(&glossary_task).unwrap(), 1);
    let _ = owner;
    fx.service
        .create_document(&requester, &order, "impact_analysis", None, 1_900_800_012)
        .unwrap();
    fx.service
        .sync_documents(&requester, &order, 1_900_800_013)
        .unwrap();
    let impact_doc = fx
        .service
        .read_document(&requester, &order, "impact_analysis", None, 1_900_800_014)
        .unwrap();
    assert!(
        impact_doc
            .content
            .contains("Empty adaptation set:** yes (justified)")
    );
    let status_doc = fx
        .service
        .read_document(
            &requester,
            &order,
            "implementation_status",
            None,
            1_900_800_015,
        )
        .unwrap();
    assert!(status_doc.content.contains("empty adaptation set: true"));
    assert!(status_doc.content.contains("resumed"));
    // Empty adaptation cannot be advanced through fake tests/verification.
    assert_eq!(
        fx.service
            .record_adaptation_tests(
                &worker,
                &order,
                &change.id,
                RecordAdaptationTestsRequest {
                    summary: "none".into(),
                    test_refs: vec!["x".into()]
                },
                1_900_800_016,
            )
            .unwrap_err()
            .code(),
        "order_adaptation_invalid_transition"
    );
}

#[test]
fn manual_markdown_override_and_interrupted_sync_survive_change_and_recover_deterministically() {
    let fx = Fixture::new();
    let owner = fx.owner();
    let requester = fx.external("customer.alpha");
    let order = fx.create_order(
        "customer.alpha",
        "Build importer",
        "Implement the archive importer.",
        1_900_900_000,
    );
    fx.service
        .activate_order(&owner, &order, 1_900_900_001)
        .unwrap();
    // Create an explicit manual override in Assignment.md.
    let assignment = fx
        .service
        .read_document(&requester, &order, "assignment", None, 1_900_900_002)
        .unwrap();
    let begin = "<!-- rcommander:managed:begin block=\"assignment\" -->";
    let start = assignment.content.find(begin).unwrap() + begin.len();
    let end = assignment.content[start..]
        .find("<!-- rcommander:managed:end -->")
        .unwrap()
        + start;
    let tampered = format!(
        "{}\nMANUAL OVERRIDE KEPT ACROSS CHANGE\n{}",
        &assignment.content[..start],
        &assignment.content[end..]
    );
    let rev = assignment.summary.artifact_revision.unwrap() as u64;
    fx.service
        .write_artifact(
            &owner,
            &order,
            WriteArtifactRequest {
                path: "Assignment.md".into(),
                content: tampered,
                expected_revision: rev,
                summary: Some("manual override".into()),
            },
            1_900_900_003,
        )
        .unwrap();
    let sync = fx
        .service
        .sync_document(&owner, &order, "assignment", 1_900_900_004)
        .unwrap();
    assert_eq!(sync.open_conflicts, 1);
    let view = fx
        .service
        .read_document(&owner, &order, "assignment", None, 1_900_900_005)
        .unwrap();
    let conflict_id = view
        .conflicts
        .iter()
        .find(|c| !c.resolved)
        .unwrap()
        .id
        .clone();
    let kept = fx
        .service
        .resolve_document_conflict(
            &owner,
            &order,
            "assignment",
            &conflict_id,
            DocumentConflictResolution::KeepManual,
            1_900_900_006,
        )
        .unwrap();
    assert!(
        kept.summary
            .overridden_blocks
            .contains(&"assignment".to_string())
    );
    // Capture status metadata before an assignment change for crash simulation.
    let before_status = fx
        .service
        .document_record_for_test(&order, "implementation_status")
        .unwrap()
        .unwrap();
    let change = fx
        .service
        .request_assignment_change(
            &requester,
            &order,
            AssignmentChangeRequest {
                title: "Importer with archive support".into(),
                description: "Extend importer to archives.".into(),
                assignment: "Implement the archive importer with verification.".into(),
                reason: "Archive support requested".into(),
                acceptance_criteria: None,
            },
            1_900_900_010,
        )
        .unwrap();
    let detail = fx.service.get_order(&requester, &order).unwrap();
    fx.service
        .accept_assignment_change(
            &requester,
            &order,
            &change.id,
            Some(detail.order.record_revision),
            1_900_900_011,
        )
        .unwrap();
    let after_change = fx
        .service
        .read_document(&requester, &order, "assignment", None, 1_900_900_012)
        .unwrap();
    assert!(
        after_change
            .content
            .contains("MANUAL OVERRIDE KEPT ACROSS CHANGE")
    );
    assert!(
        after_change
            .summary
            .overridden_blocks
            .contains(&"assignment".to_string())
    );
    // Simulate crash between artifact commit and metadata update for ImplementationStatus.md.
    fx.service
        .overwrite_document_record_for_test(before_status)
        .unwrap();
    let synced = fx
        .service
        .sync_document(&requester, &order, "implementation_status", 1_900_900_013)
        .unwrap();
    assert_eq!(synced.open_conflicts, 0);
    let status = fx
        .service
        .read_document(
            &requester,
            &order,
            "implementation_status",
            None,
            1_900_900_014,
        )
        .unwrap();
    assert!(
        status
            .content
            .contains("Accepted assignment revision:** r2")
    );
    assert!(status.content.contains("Importer with archive support"));
    assert!(status.summary.stale_blocks.is_empty());
    // Explicit reset returns the overridden block to the r2 projection.
    let rev = after_change.summary.artifact_revision.unwrap() as u64;
    let reset = fx
        .service
        .reset_document_block(
            &owner,
            &order,
            "assignment",
            "assignment",
            rev,
            1_900_900_015,
        )
        .unwrap();
    assert!(!reset.content.contains("MANUAL OVERRIDE KEPT ACROSS CHANGE"));
    assert!(reset.content.contains("Importer with archive support"));
    assert!(reset.content.contains("Accepted assignment revision:** r2"));
}

#[test]
fn unauthorized_operations_have_zero_unintended_effects_and_data_only_no_inference() {
    let fx = Fixture::new();
    let owner = fx.owner();
    let worker = fx.external("agent.worker");
    let requester = fx.external("customer.alpha");
    let observer = fx.external("observer.one");
    let outsider = fx.external("outsider");
    let base = 1_901_000_000;
    let order = fx.create_order(
        "customer.alpha",
        "Build SQLite storage",
        "Implement and verify SQLite storage.",
        base,
    );
    fx.service.activate_order(&owner, &order, base + 1).unwrap();
    fx.invite(&order, "agent.worker", OrderRole::Worker, base + 2);
    fx.invite(&order, "observer.one", OrderRole::Observer, base + 3);
    let task = fx.submit_task(
        &worker,
        &order,
        "SQLite storage layer",
        "Implement SQLite storage and tests.",
        Some("agent.worker"),
        base + 4,
    );
    start_running(&fx, &worker, &order, &task, base + 5);
    let (evidence_id, _) = complete_with_evidence(
        &fx,
        &worker,
        &order,
        &task,
        "SQLite storage tests",
        base + 10,
    );
    let change = fx
        .service
        .request_assignment_change(
            &worker,
            &order,
            AssignmentChangeRequest {
                title: "Add PostgreSQL alongside SQLite".into(),
                description: "Support PostgreSQL storage.".into(),
                assignment: "Implement PostgreSQL support alongside SQLite storage.".into(),
                reason: "Additional backend".into(),
                acceptance_criteria: None,
            },
            base + 20,
        )
        .unwrap();
    let snapshot = fx.service.get_order(&owner, &order).unwrap();
    let snapshot_events = fx
        .service
        .events(
            &owner,
            &order,
            &OrderEventQuery {
                after_seq: 0,
                limit: Some(200),
            },
        )
        .unwrap()
        .events
        .len();
    let snapshot_task_rev = fx.store.load_task(&task).unwrap().unwrap().record_revision;
    let snapshot_artifact_rev = fx
        .service
        .read_document(&requester, &order, "implementation_status", None, base + 21)
        .unwrap()
        .summary
        .artifact_revision;
    // Observer (view/export only) attempts every mutating intervention; every attempt is denied.
    let observer_attempts: Vec<Result<(), OrderError>> = vec![
        fx.service
            .request_assignment_change(
                &observer,
                &order,
                AssignmentChangeRequest {
                    title: "Observer change".into(),
                    description: String::new(),
                    assignment: "x".into(),
                    reason: "x".into(),
                    acceptance_criteria: None,
                },
                base + 30,
            )
            .map(|_| ()),
        fx.service
            .accept_assignment_change(&observer, &order, &change.id, None, base + 31)
            .map(|_| ()),
        fx.service
            .reject_assignment_change(&observer, &order, &change.id, None, base + 32)
            .map(|_| ()),
        fx.service
            .withdraw_assignment_change(&observer, &order, &change.id, None, base + 33)
            .map(|_| ()),
        fx.service
            .assess_assignment_change(&observer, &order, &change.id, base + 34)
            .map(|_| ()),
        fx.service
            .add_task_dependency(
                &observer,
                &order,
                AddTaskDependencyRequest {
                    task_id: task.clone(),
                    depends_on_task_id: task.clone(),
                },
                base + 35,
            )
            .map(|_| ()),
        fx.service
            .record_task_evidence(
                &observer,
                &order,
                &task,
                RecordTaskEvidenceRequest {
                    kind: "test_output".into(),
                    label: "denied".into(),
                    summary: None,
                    location_ref: None,
                    digest: None,
                    size_bytes: None,
                },
                base + 36,
            )
            .map(|_| ()),
        fx.service
            .write_task_artifact(
                &observer,
                &order,
                &task,
                WriteArtifactRequest {
                    path: "denied.txt".into(),
                    content: "no".into(),
                    expected_revision: 0,
                    summary: None,
                },
                base + 37,
            )
            .map(|_| ()),
        fx.service
            .write_artifact(
                &observer,
                &order,
                WriteArtifactRequest {
                    path: "denied.txt".into(),
                    content: "no".into(),
                    expected_revision: 0,
                    summary: None,
                },
                base + 38,
            )
            .map(|_| ()),
        fx.service
            .review_evidence_compatibility(
                &observer,
                &order,
                ReviewEvidenceCompatibilityRequest {
                    evidence_id: evidence_id.clone(),
                    target_assignment_revision: None,
                    compatible: true,
                    rationale: "no".into(),
                    change_request_id: None,
                },
                base + 39,
            )
            .map(|_| ()),
        fx.service
            .complete_task_with_verified_result(
                &observer,
                &order,
                &task,
                snapshot_task_rev,
                CompleteTaskRequest {
                    summary: "no".into(),
                    verification_code: "no".into(),
                    evidence_refs: vec![evidence_id.clone()],
                    note: None,
                },
                base + 40,
            )
            .map(|_| ()),
    ];
    for result in observer_attempts {
        assert_unauthorized(result.unwrap_err(), "order_capability_denied");
    }
    // Outsider has no content and zero effects on every read/write intervention path.
    for result in [
        fx.service.get_order(&outsider, &order).map(|_| ()),
        fx.service
            .deliver_events(&outsider, &order, 0, Some(10), base + 50)
            .map(|_| ()),
        fx.service
            .event_delivery_status(&outsider, &order)
            .map(|_| ()),
        fx.service
            .events(&outsider, &order, &OrderEventQuery::default())
            .map(|_| ()),
        fx.service
            .accept_assignment_change(&outsider, &order, &change.id, None, base + 51)
            .map(|_| ()),
        fx.service
            .impact_report(&outsider, &order, &change.id)
            .map(|_| ()),
        fx.service
            .add_task_dependency(
                &outsider,
                &order,
                AddTaskDependencyRequest {
                    task_id: task.clone(),
                    depends_on_task_id: task.clone(),
                },
                base + 52,
            )
            .map(|_| ()),
    ] {
        assert_unauthorized(result.unwrap_err(), "order_not_found");
    }
    let after = fx.service.get_order(&owner, &order).unwrap();
    assert_eq!(after.order.record_revision, snapshot.order.record_revision);
    assert_eq!(after.change_requests.len(), snapshot.change_requests.len());
    assert_eq!(after.revisions.len(), snapshot.revisions.len());
    assert_eq!(
        fx.store.load_task(&task).unwrap().unwrap().record_revision,
        snapshot_task_rev
    );
    assert_eq!(
        fx.service
            .events(
                &owner,
                &order,
                &OrderEventQuery {
                    after_seq: 0,
                    limit: Some(200)
                }
            )
            .unwrap()
            .events
            .len(),
        snapshot_events
    );
    assert_eq!(
        fx.service
            .read_document(&requester, &order, "implementation_status", None, base + 53)
            .unwrap()
            .summary
            .artifact_revision,
        snapshot_artifact_rev
    );
    assert!(
        !fx.service
            .get_order(&owner, &order)
            .unwrap()
            .artifacts
            .iter()
            .any(|a| a.path == "denied.txt")
    );
    // Document/issue content is data-only, order operations create no tasks, and exports exclude
    // residential/memory/mail data.
    let export = fx
        .service
        .export_order(&requester, &order, base + 54)
        .unwrap();
    assert_eq!(export.content_trust, "data_only");
    assert!(
        export
            .excludes
            .iter()
            .any(|item| item.contains("personal memory"))
    );
    assert!(
        export
            .excludes
            .iter()
            .any(|item| item.contains("private mailboxes"))
    );
    assert!(
        export
            .excludes
            .iter()
            .any(|item| item.contains("personal residence"))
    );
    assert_eq!(fx.service.list_tasks(&owner, &order).unwrap().len(), 1);
    let export_json = serde_json::to_string(&export).unwrap();
    assert!(!export_json.contains("memory_entries"));
    assert!(!export_json.contains("inference_requested\":true"));
}

#[test]
fn concurrent_simultaneous_assignment_change_requests_are_durable_and_only_one_accepts() {
    use std::sync::{Arc, Barrier};
    let fx = Fixture::new();
    let owner = fx.owner();
    let base = 1_901_100_000;
    let order = fx.create_order("customer.alpha", "Quiet order", "Keep things steady.", base);
    fx.service.activate_order(&owner, &order, base + 1).unwrap();
    let service_a = fx.service.clone();
    let service_b = fx.service.clone();
    let barrier = Arc::new(Barrier::new(2));
    let order_a = order.clone();
    let order_b = order.clone();
    let barrier_a = barrier.clone();
    let barrier_b = barrier.clone();
    let actor_a = OrderActor::external("customer.alpha").unwrap();
    let actor_b = OrderActor::external("customer.alpha").unwrap();
    let handle_a = std::thread::spawn(move || {
        barrier_a.wait();
        service_a.request_assignment_change(
            &actor_a,
            &order_a,
            AssignmentChangeRequest {
                title: "Add glossary".into(),
                description: "Add glossary appendix.".into(),
                assignment: "Translate and add glossary.".into(),
                reason: "Glossary".into(),
                acceptance_criteria: None,
            },
            base + 10,
        )
    });
    let handle_b = std::thread::spawn(move || {
        barrier_b.wait();
        service_b.request_assignment_change(
            &actor_b,
            &order_b,
            AssignmentChangeRequest {
                title: "Add summary".into(),
                description: "Add summary.".into(),
                assignment: "Add a summary paragraph.".into(),
                reason: "Summary".into(),
                acceptance_criteria: None,
            },
            base + 11,
        )
    });
    let first = handle_a.join().unwrap().unwrap();
    let second = handle_b.join().unwrap().unwrap();
    assert_ne!(first.id, second.id);
    assert_eq!(first.stage, ChangeLifecycleStage::ImpactReady);
    assert_eq!(second.stage, ChangeLifecycleStage::ImpactReady);
    let detail = fx.service.get_order(&owner, &order).unwrap();
    assert_eq!(detail.order.current_assignment_revision, 1);
    assert_eq!(detail.change_requests.len(), 2);
    assert!(
        detail
            .change_requests
            .iter()
            .all(|c| c.status == ChangeRequestStatus::Requested && c.impact.is_some())
    );
    let page = fx
        .service
        .events(
            &owner,
            &order,
            &OrderEventQuery {
                after_seq: 0,
                limit: Some(200),
            },
        )
        .unwrap();
    assert_eq!(
        page.events
            .iter()
            .filter(|e| e.kind == "change_requested")
            .count(),
        2
    );
    let accepted = fx
        .service
        .accept_assignment_change(
            &owner,
            &order,
            &first.id,
            Some(detail.order.record_revision),
            base + 20,
        )
        .unwrap();
    assert_eq!(accepted.order.current_assignment_revision, 2);
    assert_eq!(
        fx.service
            .accept_assignment_change(&owner, &order, &second.id, None, base + 21)
            .unwrap_err()
            .code(),
        "order_change_request_stale"
    );
}
