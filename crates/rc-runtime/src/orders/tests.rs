use super::*;
use crate::durable_tasks::{SqliteTaskStore, TaskState};
use crate::session_store::{SESSION_DATABASE_FILE, profile_identity};
use std::path::PathBuf;
use tempfile::TempDir;

struct Fixture {
    dir: TempDir,
    #[allow(dead_code)]
    profile_dir: PathBuf,
    #[allow(dead_code)]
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

    fn create(&self, requester: Option<&str>, title: &str, now: i64) -> OrderDetail {
        self.service
            .create_order(
                &self.owner(),
                CreateOrderRequest {
                    requester_id: requester.map(str::to_string),
                    title: title.into(),
                    description: format!("{title} description"),
                    assignment: format!("Original assignment for {title}"),
                    acceptance_criteria: vec!["Visible evidence".into()],
                },
                now,
            )
            .unwrap()
    }

    fn invite(&self, order: &str, principal: &str, role: OrderRole, now: i64) -> OrderDetail {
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
            .unwrap()
    }
}

#[test]
fn order_lifecycle_assignment_revisions_and_technical_outcome_distinction() {
    let fx = Fixture::new();
    let created = fx.create(None, "Translate handbook", 1_700_100_000);
    let order_id = created.order.id.clone();
    assert!(order_id.starts_with("ord:"));
    assert_eq!(created.order.state, OrderState::Created);
    assert_eq!(created.order.requester_id, "owner");
    assert_eq!(created.revisions.len(), 1);
    assert!(created.order.verify_digest());
    assert!(created.assignment.verify_digest());
    assert_eq!(created.content_trust, "data_only");
    // Activate, pause, resume.
    let active = fx
        .service
        .activate_order(&fx.owner(), &order_id, 1_700_100_010)
        .unwrap();
    assert_eq!(active.order.state, OrderState::Active);
    let paused = fx
        .service
        .pause_order(
            &fx.owner(),
            &order_id,
            Some("waiting for inputs".into()),
            1_700_100_011,
        )
        .unwrap();
    assert_eq!(paused.order.state, OrderState::Paused);
    assert!(
        fx.service
            .write_artifact(
                &fx.owner(),
                &order_id,
                WriteArtifactRequest {
                    path: "draft.md".into(),
                    content: "x".into(),
                    expected_revision: 0,
                    summary: None
                },
                1_700_100_012
            )
            .is_err()
    );
    let resumed = fx
        .service
        .resume_order(&fx.owner(), &order_id, None, 1_700_100_013)
        .unwrap();
    assert_eq!(resumed.order.state, OrderState::Active);
    // Worker requests an assignment change; it is recorded but does not silently alter the order.
    fx.invite(&order_id, "agent.worker", OrderRole::Worker, 1_700_100_014);
    let worker = fx.external("agent.worker");
    let change = fx
        .service
        .request_assignment_change(
            &worker,
            &order_id,
            AssignmentChangeRequest {
                title: "Translate handbook and glossary".into(),
                description: "Expanded scope".into(),
                assignment: "Translate the handbook and the glossary appendix.".into(),
                reason: "Requester asked for glossary".into(),
                acceptance_criteria: None,
            },
            1_700_100_015,
        )
        .unwrap();
    assert_eq!(change.status, ChangeRequestStatus::Requested);
    let before_accept = fx.service.get_order(&worker, &order_id).unwrap();
    assert_eq!(before_accept.order.current_assignment_revision, 1);
    assert_eq!(
        before_accept.order.original_assignment,
        "Original assignment for Translate handbook"
    );
    // Worker cannot accept their own change; owner/requester can.
    assert_eq!(
        fx.service
            .accept_assignment_change(&worker, &order_id, &change.id, None, 1_700_100_016)
            .unwrap_err()
            .code(),
        "order_capability_denied"
    );
    let accepted = fx
        .service
        .accept_assignment_change(
            &fx.owner(),
            &order_id,
            &change.id,
            Some(before_accept.order.record_revision),
            1_700_100_017,
        )
        .unwrap();
    assert_eq!(accepted.order.current_assignment_revision, 2);
    assert_eq!(accepted.order.title, "Translate handbook and glossary");
    assert_eq!(
        accepted.order.original_assignment,
        "Original assignment for Translate handbook"
    );
    assert_eq!(accepted.revisions.len(), 2);
    assert_eq!(
        accepted.revisions[1].change_request_id.as_deref(),
        Some(change.id.as_str())
    );
    assert_eq!(
        accepted.assignment.assignment,
        "Translate the handbook and the glossary appendix."
    );
    // A rejected change leaves the accepted revision unchanged.
    let second = fx
        .service
        .request_assignment_change(
            &worker,
            &order_id,
            AssignmentChangeRequest {
                title: "Later".into(),
                description: String::new(),
                assignment: "Later assignment".into(),
                reason: "try".into(),
                acceptance_criteria: None,
            },
            1_700_100_018,
        )
        .unwrap();
    let rejected = fx
        .service
        .reject_assignment_change(
            &fx.owner(),
            &order_id,
            &second.id,
            Some("not now".into()),
            1_700_100_019,
        )
        .unwrap();
    assert_eq!(rejected.status, ChangeRequestStatus::Rejected);
    assert_eq!(
        fx.service
            .get_order(&fx.owner(), &order_id)
            .unwrap()
            .order
            .current_assignment_revision,
        2
    );
    // Technical failure is distinct from cancellation and from the intellectual/business outcome.
    let failed = fx
        .service
        .record_technical_failure(
            &worker,
            &order_id,
            "Translation tool crashed on table 3".into(),
            None,
            1_700_100_020,
        )
        .unwrap();
    assert_eq!(failed.order.state, OrderState::Active);
    assert!(failed.order.technical_failure.is_some());
    assert!(failed.order.outcome.is_none());
    let completed = fx
        .service
        .complete_order(
            &fx.owner(),
            &order_id,
            OrderOutcome::AcceptedWithNotes,
            Some("Accepted with minor notes".into()),
            1_700_100_021,
        )
        .unwrap();
    assert_eq!(completed.order.state, OrderState::Completed);
    assert_eq!(
        completed.order.outcome,
        Some(OrderOutcome::AcceptedWithNotes)
    );
    assert!(completed.order.cancellation_reason.is_none());
    assert!(completed.order.technical_failure.is_some());
    // Terminal order refuses more work; a separate order cancels explicitly with a reason.
    assert_eq!(
        fx.service
            .pause_order(&fx.owner(), &order_id, None, 1_700_100_022)
            .unwrap_err()
            .code(),
        "order_invalid_transition"
    );
    let other = fx.create(None, "Newsletter", 1_700_100_030);
    let cancelled = fx
        .service
        .cancel_order(
            &fx.owner(),
            &other.order.id,
            "Requester withdrew".into(),
            1_700_100_031,
        )
        .unwrap();
    assert_eq!(cancelled.order.state, OrderState::Cancelled);
    assert_eq!(
        cancelled.order.cancellation_reason.as_deref(),
        Some("Requester withdrew")
    );
    assert!(cancelled.order.outcome.is_none());
    // Event timeline contains lifecycle, change and failure events in order.
    let page = fx
        .service
        .events(&fx.owner(), &order_id, &OrderEventQuery::default())
        .unwrap();
    let kinds: Vec<&str> = page
        .events
        .iter()
        .map(|event| event.kind.as_str())
        .collect();
    assert!(kinds.contains(&"order_created"));
    assert!(kinds.contains(&"order_activated"));
    assert!(kinds.contains(&"change_requested"));
    assert!(kinds.contains(&"assignment_revision"));
    assert!(kinds.contains(&"technical_failure"));
    assert!(kinds.contains(&"order_completed"));
    assert!(page.events.windows(2).all(|pair| pair[0].seq < pair[1].seq));
}

#[test]
fn two_customers_two_orders_worker_shared_drawer_conflict_handoff_and_revocation() {
    let fx = Fixture::new();
    let alpha = fx.external("customer.alpha");
    let beta = fx.external("customer.beta");
    let worker = fx.external("agent.worker");
    let replacement = fx.external("agent.replacement");
    let a = fx.create(Some("customer.alpha"), "Alpha order", 1_700_200_000);
    let b = fx.create(Some("customer.beta"), "Beta order", 1_700_200_001);
    let a_id = a.order.id.clone();
    let b_id = b.order.id.clone();
    assert_eq!(a.order.requester_id, "customer.alpha");
    assert_eq!(b.order.requester_id, "customer.beta");
    for order_id in [&a_id, &b_id] {
        fx.invite(order_id, "agent.worker", OrderRole::Worker, 1_700_200_010);
        fx.invite(
            order_id,
            "agent.replacement",
            OrderRole::Worker,
            1_700_200_011,
        );
        fx.service
            .activate_order(&fx.owner(), order_id, 1_700_200_012)
            .unwrap();
    }
    // Requester A observes live creation and modification in their own order only.
    let draft = "fn greeting() {\n    \"hello\"\n}\n";
    let receipt = fx
        .service
        .write_artifact(
            &worker,
            &a_id,
            WriteArtifactRequest {
                path: "src/lib.rs".into(),
                content: draft.into(),
                expected_revision: 0,
                summary: Some("initial draft".into()),
            },
            1_700_200_020,
        )
        .unwrap();
    assert_eq!(receipt.artifact.current_revision, 1);
    assert!(receipt.diff_summary.contains("+"));
    let observed = fx
        .service
        .read_artifact(&alpha, &a_id, "src/lib.rs", None, 1_700_200_021)
        .unwrap();
    assert_eq!(observed.content, draft);
    assert!(observed.is_current);
    // The same worker writes a different artifact in order B; neither customer can cross-read.
    fx.service
        .write_artifact(
            &worker,
            &b_id,
            WriteArtifactRequest {
                path: "beta.txt".into(),
                content: "beta secret draft".into(),
                expected_revision: 0,
                summary: None,
            },
            1_700_200_022,
        )
        .unwrap();
    assert_eq!(
        fx.service.get_order(&alpha, &a_id).unwrap().artifacts.len(),
        1
    );
    assert_eq!(
        fx.service.get_order(&beta, &b_id).unwrap().artifacts.len(),
        1
    );
    assert_eq!(
        fx.service.get_order(&alpha, &b_id).unwrap_err().code(),
        "order_not_found"
    );
    assert_eq!(
        fx.service.get_order(&beta, &a_id).unwrap_err().code(),
        "order_not_found"
    );
    assert_eq!(
        fx.service
            .events(&alpha, &b_id, &OrderEventQuery::default())
            .unwrap_err()
            .code(),
        "order_not_found"
    );
    assert_eq!(
        fx.service
            .export_order(&alpha, &b_id, 1_700_200_023)
            .unwrap_err()
            .code(),
        "order_not_found"
    );
    assert!(
        fx.service
            .list_orders(&alpha)
            .unwrap()
            .iter()
            .all(|order| order.id == a_id)
    );
    assert!(
        fx.service
            .read_artifact(&beta, &a_id, "src/lib.rs", None, 1_700_200_024)
            .is_err()
    );
    let export_a = serde_json::to_string(
        &fx.service
            .export_order(&alpha, &a_id, 1_700_200_025)
            .unwrap(),
    )
    .unwrap();
    assert!(!export_a.contains("beta secret draft"));
    assert!(!export_a.contains("Beta order"));
    // Comment attached to a selected line; attribution survives later edits and goes stale.
    let comment = fx
        .service
        .add_comment(
            &alpha,
            &a_id,
            AddCommentRequest {
                artifact_id: Some(receipt.artifact.id.clone()),
                artifact_path: None,
                artifact_revision: Some(1),
                line: Some(2),
                column: Some(5),
                body: "Should this be configurable?".into(),
            },
            1_700_200_030,
        )
        .unwrap();
    assert_eq!(comment.location_status, CommentLocationStatus::Current);
    assert!(!comment.stale);
    // Concurrent requester and worker modifications from the same base revision: one wins, the
    // other gets an explicit conflict without overwriting the winner's file.
    let worker_write = WriteArtifactRequest {
        path: "src/lib.rs".into(),
        content: "fn greeting() {\n    \"hello world\"\n}\n".into(),
        expected_revision: 1,
        summary: Some("worker edit".into()),
    };
    let requester_write = WriteArtifactRequest {
        path: "src/lib.rs".into(),
        content: "fn greeting() {\n    \"HELLO\"\n}\n".into(),
        expected_revision: 1,
        summary: Some("requester edit".into()),
    };
    let first = fx
        .service
        .write_artifact(&worker, &a_id, worker_write, 1_700_200_040);
    let second = fx
        .service
        .write_artifact(&alpha, &a_id, requester_write, 1_700_200_041);
    let (winner, loser) = match (first, second) {
        (Ok(win), Err(err)) => (win, err),
        (Err(err), Ok(win)) => (win, err),
        other => panic!("expected one success and one conflict, got {other:?}"),
    };
    assert_eq!(loser.code(), "order_artifact_conflict");
    assert_eq!(winner.artifact.current_revision, 2);
    let latest = fx
        .service
        .read_artifact(&worker, &a_id, "src/lib.rs", None, 1_700_200_042)
        .unwrap();
    assert_eq!(
        latest.content,
        if winner.revision.author_id == "customer.alpha" {
            "fn greeting() {\n    \"HELLO\"\n}\n"
        } else {
            "fn greeting() {\n    \"hello world\"\n}\n"
        }
    );
    let comments = fx.service.list_comments(&alpha, &a_id).unwrap();
    assert!(comments[0].stale);
    assert_eq!(
        comments[0].location_status,
        CommentLocationStatus::LineChanged
    );
    assert_eq!(comments[0].comment.author_id, "customer.alpha");
    // Failed experiment + recorded test evidence in order A, visible to requester.
    let task = fx
        .service
        .submit_task(
            &worker,
            &a_id,
            SubmitTaskRequest {
                title: "Try translation script".into(),
                objective: "Attempt automated translation and record test evidence.".into(),
                task_type: None,
                domain: None,
                responsible_worker_id: None,
                parent_task_id: None,
            },
            1_700_200_050,
        )
        .unwrap();
    let task_id = task.task.as_ref().unwrap().id.clone();
    assert_eq!(task.task.as_ref().unwrap().state, TaskState::Created);
    assert_eq!(task.link.assignment_revision, 1);
    fx.service
        .transition_task(
            &worker,
            &a_id,
            &task_id,
            task.task.as_ref().unwrap().record_revision,
            TaskState::Ready,
            None,
            1_700_200_051,
        )
        .unwrap();
    let running = fx
        .service
        .transition_task(
            &worker,
            &a_id,
            &task_id,
            2,
            TaskState::Running,
            None,
            1_700_200_052,
        )
        .unwrap();
    let failed = fx
        .service
        .transition_task(
            &worker,
            &a_id,
            &task_id,
            running.task.as_ref().unwrap().record_revision,
            TaskState::Failed,
            Some("table layout parse failed".into()),
            1_700_200_053,
        )
        .unwrap();
    assert_eq!(failed.task.as_ref().unwrap().state, TaskState::Failed);
    fx.service
        .write_artifact(
            &worker,
            &a_id,
            WriteArtifactRequest {
                path: "evidence/test-output.txt".into(),
                content: "FAIL table 3: unexpected column".into(),
                expected_revision: 0,
                summary: Some("failed experiment output".into()),
            },
            1_700_200_054,
        )
        .unwrap();
    let receipt = fx
        .service
        .record_task_evidence(
            &worker,
            &a_id,
            &task_id,
            RecordTaskEvidenceRequest {
                kind: "test_output".into(),
                label: "Failed experiment".into(),
                summary: Some("table 3 parse failure".into()),
                location_ref: Some("artifact:evidence/test-output.txt".into()),
                digest: None,
                size_bytes: None,
            },
            1_700_200_055,
        )
        .unwrap();
    assert_eq!(receipt.evidence.task_id, task_id);
    // The worker on both orders cannot use order B to touch order A's task.
    assert_eq!(
        fx.service
            .transition_task(
                &worker,
                &b_id,
                &task_id,
                failed.task.as_ref().unwrap().record_revision,
                TaskState::Cancelled,
                None,
                1_700_200_056
            )
            .unwrap_err()
            .code(),
        "order_task_not_found"
    );
    // Handoff to replacement worker creates a checkpoint; removal preserves drawer and blocks the old worker immediately.
    let handoff = fx
        .service
        .handoff(
            &worker,
            &a_id,
            "agent.replacement",
            "Shift ended; drawer is ready".into(),
            Some("Resume from src/lib.rs".into()),
            1_700_200_060,
        )
        .unwrap();
    assert_eq!(handoff.kind, OrderCheckpointKind::Handoff);
    assert_eq!(
        fx.service
            .get_order(&alpha, &a_id)
            .unwrap()
            .order
            .assigned_worker_id
            .as_deref(),
        Some("agent.replacement")
    );
    fx.service
        .remove_participant(&alpha, &a_id, "agent.worker", 1_700_200_061)
        .unwrap();
    assert_eq!(
        fx.service.get_order(&worker, &a_id).unwrap_err().code(),
        "order_not_found"
    );
    assert_eq!(
        fx.service
            .read_artifact(&worker, &a_id, "src/lib.rs", None, 1_700_200_062)
            .unwrap_err()
            .code(),
        "order_not_found"
    );
    assert_eq!(
        fx.service
            .events(&worker, &a_id, &OrderEventQuery::default())
            .unwrap_err()
            .code(),
        "order_not_found"
    );
    // Replacement resumes from the shared drawer and checkpoint without the former worker's memory.
    let resumed = fx
        .service
        .read_artifact(&replacement, &a_id, "src/lib.rs", None, 1_700_200_063)
        .unwrap();
    assert_eq!(resumed.content, latest.content);
    let detail = fx.service.get_order(&replacement, &a_id).unwrap();
    assert_eq!(detail.checkpoints[0].note, "Shift ended; drawer is ready");
    assert_eq!(
        detail.tasks[0].task.as_ref().unwrap().state,
        TaskState::Failed
    );
    // Replacement takes over; requester can still export only this order.
    let takeover = fx
        .service
        .takeover(
            &replacement,
            &a_id,
            "Replacement took over".into(),
            None,
            1_700_200_064,
        )
        .unwrap();
    assert_eq!(takeover.kind, OrderCheckpointKind::Takeover);
    assert_eq!(
        fx.service
            .get_order(&alpha, &a_id)
            .unwrap()
            .order
            .assigned_worker_id
            .as_deref(),
        Some("agent.replacement")
    );
    // Reconnect replay with bounded pages.
    let page1 = fx
        .service
        .events(
            &alpha,
            &a_id,
            &OrderEventQuery {
                after_seq: 0,
                limit: Some(3),
            },
        )
        .unwrap();
    assert_eq!(page1.events.len(), 3);
    assert!(page1.has_more);
    let page2 = fx
        .service
        .events(
            &alpha,
            &a_id,
            &OrderEventQuery {
                after_seq: page1.next_cursor,
                limit: Some(200),
            },
        )
        .unwrap();
    assert!(
        page2
            .events
            .iter()
            .all(|event| event.seq > page1.next_cursor)
    );
    let ack = fx
        .service
        .acknowledge_events(&alpha, &a_id, page2.next_cursor, 1_700_200_070)
        .unwrap();
    assert_eq!(ack, page2.next_cursor);
    assert_eq!(
        fx.service
            .events(&alpha, &a_id, &OrderEventQuery::default())
            .unwrap()
            .acknowledged_seq,
        ack
    );
}

#[test]
fn capabilities_isolation_and_unauthorized_actions_are_enforced() {
    let fx = Fixture::new();
    let a = fx.create(Some("customer.a"), "Private order A", 1_700_300_000);
    let order_id = a.order.id.clone();
    fx.invite(&order_id, "agent.worker", OrderRole::Worker, 1_700_300_001);
    fx.invite(
        &order_id,
        "observer.one",
        OrderRole::Observer,
        1_700_300_002,
    );
    fx.service
        .activate_order(&fx.owner(), &order_id, 1_700_300_003)
        .unwrap();
    let owner = fx.owner();
    let customer = fx.external("customer.a");
    let worker = fx.external("agent.worker");
    let observer = fx.external("observer.one");
    let outsider = fx.external("customer.b");
    // External actor cannot choose a different requester.
    let denied = fx
        .service
        .create_order(
            &worker,
            CreateOrderRequest {
                requester_id: Some("customer.a".into()),
                title: "Spoof".into(),
                description: String::new(),
                assignment: "Spoof".into(),
                acceptance_criteria: vec![],
            },
            1_700_300_004,
        )
        .unwrap_err();
    assert_eq!(denied.code(), "order_identity_not_allowed");
    // External customer creates own order and becomes requester automatically.
    let own = fx
        .service
        .create_order(
            &fx.external("customer.self"),
            CreateOrderRequest {
                requester_id: Some("someone.else".into()),
                title: "No".into(),
                description: String::new(),
                assignment: "No".into(),
                acceptance_criteria: vec![],
            },
            1_700_300_005,
        )
        .unwrap_err();
    assert_eq!(own.code(), "order_identity_not_allowed");
    // Outsider sees nothing and cannot read events/artifacts/export; errors reveal no order data.
    for result in [
        fx.service.get_order(&outsider, &order_id).map(|_| ()),
        fx.service
            .events(&outsider, &order_id, &OrderEventQuery::default())
            .map(|_| ()),
        fx.service.list_artifacts(&outsider, &order_id).map(|_| ()),
        fx.service
            .export_order(&outsider, &order_id, 1_700_300_006)
            .map(|_| ()),
    ] {
        let error = result.unwrap_err();
        assert_eq!(error.code(), "order_not_found");
        assert!(!error.message().contains("Private order A"));
        assert!(!error.message().contains("customer.a"));
    }
    assert!(fx.service.list_orders(&outsider).unwrap().is_empty());
    // Observer can view/export but cannot comment/edit/manage.
    assert!(fx.service.get_order(&observer, &order_id).is_ok());
    assert_eq!(
        fx.service
            .write_artifact(
                &observer,
                &order_id,
                WriteArtifactRequest {
                    path: "x.txt".into(),
                    content: "x".into(),
                    expected_revision: 0,
                    summary: None
                },
                1_700_300_007
            )
            .unwrap_err()
            .code(),
        "order_capability_denied"
    );
    assert_eq!(
        fx.service
            .add_comment(
                &observer,
                &order_id,
                AddCommentRequest {
                    artifact_id: None,
                    artifact_path: None,
                    artifact_revision: None,
                    line: None,
                    column: None,
                    body: "note".into()
                },
                1_700_300_008
            )
            .unwrap_err()
            .code(),
        "order_capability_denied"
    );
    // Worker cannot invite/remove, complete/cancel or accept assignment changes.
    assert_eq!(
        fx.service
            .invite_participant(
                &worker,
                &order_id,
                InviteParticipantRequest {
                    principal_id: "new.worker".into(),
                    role: OrderRole::Worker,
                    capabilities: None
                },
                1_700_300_009
            )
            .unwrap_err()
            .code(),
        "order_capability_denied"
    );
    assert_eq!(
        fx.service
            .remove_participant(&worker, &order_id, "observer.one", 1_700_300_010)
            .unwrap_err()
            .code(),
        "order_capability_denied"
    );
    assert_eq!(
        fx.service
            .cancel_order(&worker, &order_id, "no".into(), 1_700_300_011)
            .unwrap_err()
            .code(),
        "order_capability_denied"
    );
    let change = fx
        .service
        .request_assignment_change(
            &worker,
            &order_id,
            AssignmentChangeRequest {
                title: "Changed".into(),
                description: String::new(),
                assignment: "Changed assignment".into(),
                reason: "needed".into(),
                acceptance_criteria: None,
            },
            1_700_300_012,
        )
        .unwrap();
    assert_eq!(
        fx.service
            .accept_assignment_change(&worker, &order_id, &change.id, None, 1_700_300_013)
            .unwrap_err()
            .code(),
        "order_capability_denied"
    );
    // Requester cannot remove themselves; requester can remove observer.
    assert_eq!(
        fx.service
            .remove_participant(&customer, &order_id, "customer.a", 1_700_300_014)
            .unwrap_err()
            .code(),
        "order_capability_denied"
    );
    fx.invite(
        &order_id,
        "observer.two",
        OrderRole::Observer,
        1_700_300_015,
    );
    fx.service
        .remove_participant(&customer, &order_id, "observer.two", 1_700_300_016)
        .unwrap();
    // Decision + order-level comment are visible and attributed; requester edits file.
    let decision = fx
        .service
        .add_decision(
            &customer,
            &order_id,
            AddDecisionRequest {
                title: "Use British spelling".into(),
                body: "Keep consistent en-GB spelling.".into(),
                alternatives: Some("en-US".into()),
                unresolved: None,
            },
            1_700_300_017,
        )
        .unwrap();
    assert_eq!(decision.author_id, "customer.a");
    let comment = fx
        .service
        .add_comment(
            &customer,
            &order_id,
            AddCommentRequest {
                artifact_id: None,
                artifact_path: None,
                artifact_revision: None,
                line: None,
                column: None,
                body: "Please keep the tone concise.".into(),
            },
            1_700_300_018,
        )
        .unwrap();
    assert_eq!(comment.location_status, CommentLocationStatus::Unanchored);
    let write = fx
        .service
        .write_artifact(
            &customer,
            &order_id,
            WriteArtifactRequest {
                path: "notes/spec.md".into(),
                content: "# Spec\nConcise copy\n".into(),
                expected_revision: 0,
                summary: Some("requester draft".into()),
            },
            1_700_300_019,
        )
        .unwrap();
    assert_eq!(write.artifact.created_by, "customer.a");
    // Path traversal and absolute paths are unsafe for every actor.
    for bad in [
        "../escape.txt",
        "/abs.txt",
        "a/../../b",
        "a\\b.txt",
        "CON.txt",
        "a//b.txt",
    ] {
        let error = fx
            .service
            .write_artifact(
                &owner,
                &order_id,
                WriteArtifactRequest {
                    path: bad.into(),
                    content: "x".into(),
                    expected_revision: 0,
                    summary: None,
                },
                1_700_300_020,
            )
            .unwrap_err();
        assert_eq!(error.code(), "order_invalid_arguments", "{bad}: {error}");
    }
    assert!(!fx.dir.path().join("escape.txt").exists());
    // Export includes only this order and labels content as data only.
    let export = fx
        .service
        .export_order(&customer, &order_id, 1_700_300_021)
        .unwrap();
    assert_eq!(export.scope, format!("order:{order_id}"));
    assert_eq!(export.content_trust, "data_only");
    assert!(
        export
            .comments
            .iter()
            .any(|c| c.comment.body.contains("concise"))
    );
    assert!(
        export
            .decisions
            .iter()
            .any(|d| d.title == "Use British spelling")
    );
}

#[test]
fn shared_drawer_revision_history_stale_locations_and_recovery() {
    let fx = Fixture::new();
    let order = fx.create(None, "Recovery order", 1_700_400_000);
    let order_id = order.order.id.clone();
    fx.service
        .activate_order(&fx.owner(), &order_id, 1_700_400_001)
        .unwrap();
    let write1 = fx
        .service
        .write_artifact(
            &fx.owner(),
            &order_id,
            WriteArtifactRequest {
                path: "draft.md".into(),
                content: "line one\nline two\nline three\n".into(),
                expected_revision: 0,
                summary: Some("v1".into()),
            },
            1_700_400_002,
        )
        .unwrap();
    assert_eq!(write1.artifact.current_revision, 1);
    let comment = fx
        .service
        .add_comment(
            &fx.owner(),
            &order_id,
            AddCommentRequest {
                artifact_id: Some(write1.artifact.id.clone()),
                artifact_path: None,
                artifact_revision: None,
                line: Some(2),
                column: Some(1),
                body: "Check this line".into(),
            },
            1_700_400_003,
        )
        .unwrap();
    assert_eq!(comment.location_status, CommentLocationStatus::Current);
    // Simulate an interrupted working-copy materialization: the committed object is intact.
    let drawer_file = fx.service.drawer_root(&order_id).unwrap().join("draft.md");
    assert!(drawer_file.exists());
    std::fs::remove_file(&drawer_file).unwrap();
    let repaired = fx
        .service
        .read_artifact(&fx.owner(), &order_id, "draft.md", None, 1_700_400_004)
        .unwrap();
    assert_eq!(repaired.content, "line one\nline two\nline three\n");
    assert!(drawer_file.exists());
    // Write revision 2 changing line 2; old comment stays attributed but location is stale.
    let write2 = fx
        .service
        .write_artifact(
            &fx.owner(),
            &order_id,
            WriteArtifactRequest {
                path: "draft.md".into(),
                content: "line one\nchanged two\nline three\n".into(),
                expected_revision: 1,
                summary: Some("v2".into()),
            },
            1_700_400_005,
        )
        .unwrap();
    assert_eq!(write2.artifact.current_revision, 2);
    let stale = fx.service.list_comments(&fx.owner(), &order_id).unwrap();
    assert_eq!(stale[0].location_status, CommentLocationStatus::LineChanged);
    assert!(stale[0].stale);
    assert_eq!(stale[0].comment.author_id, "owner");
    assert_eq!(stale[0].current_line_text.as_deref(), Some("changed two"));
    // Historical revision read and diff remain available; current working file is latest.
    let rev1 = fx
        .service
        .read_artifact(&fx.owner(), &order_id, "draft.md", Some(1), 1_700_400_006)
        .unwrap();
    assert!(!rev1.is_current);
    assert_eq!(rev1.content, "line one\nline two\nline three\n");
    let diff = fx
        .service
        .diff_artifact(&fx.owner(), &order_id, "draft.md", Some(1), Some(2))
        .unwrap();
    assert_eq!(diff.added_lines, 1);
    assert_eq!(diff.removed_lines, 1);
    assert!(diff.diff.contains("- line two"));
    assert!(diff.diff.contains("+ changed two"));
    // Stale expected revision is refused before touching the working file.
    let before = std::fs::read(&drawer_file).unwrap();
    let conflict = fx
        .service
        .write_artifact(
            &fx.owner(),
            &order_id,
            WriteArtifactRequest {
                path: "draft.md".into(),
                content: "must not land".into(),
                expected_revision: 1,
                summary: None,
            },
            1_700_400_007,
        )
        .unwrap_err();
    assert_eq!(conflict.code(), "order_artifact_conflict");
    assert_eq!(std::fs::read(&drawer_file).unwrap(), before);
    // A fresh service/store over the same profile recovers order, artifacts and events.
    let reopened_store = SqliteTaskStore::open_for_profile(
        fx.profile_dir.join(SESSION_DATABASE_FILE),
        &profile_identity(&fx.profile_dir),
    )
    .unwrap();
    let reopened = OrderService::new(reopened_store, fx.dir.path().join("orders"));
    let detail = reopened.get_order(&fx.owner(), &order_id).unwrap();
    assert_eq!(detail.order.title, "Recovery order");
    assert_eq!(detail.artifacts[0].current_revision, 2);
    assert_eq!(
        detail.comments[0].location_status,
        CommentLocationStatus::LineChanged
    );
    assert!(
        reopened
            .events(&fx.owner(), &order_id, &OrderEventQuery::default())
            .unwrap()
            .events
            .iter()
            .any(|event| event.kind == "artifact_updated")
    );
}

#[test]
fn order_event_replay_is_bounded_and_acknowledgement_is_monotonic() {
    let fx = Fixture::new();
    let order = fx.create(None, "Replay order", 1_700_500_000);
    let id = order.order.id.clone();
    fx.service
        .activate_order(&fx.owner(), &id, 1_700_500_001)
        .unwrap();
    for index in 0..4 {
        fx.service
            .add_comment(
                &fx.owner(),
                &id,
                AddCommentRequest {
                    artifact_id: None,
                    artifact_path: None,
                    artifact_revision: None,
                    line: None,
                    column: None,
                    body: format!("comment {index}"),
                },
                1_700_500_002 + index,
            )
            .unwrap();
    }
    let page = fx
        .service
        .events(
            &fx.owner(),
            &id,
            &OrderEventQuery {
                after_seq: 0,
                limit: Some(2),
            },
        )
        .unwrap();
    assert_eq!(page.events.len(), 2);
    assert!(page.has_more);
    assert_eq!(page.next_cursor, page.events[1].seq);
    assert!(page.events.iter().all(|event| event.verify_digest()));
    let full = fx
        .service
        .events(
            &fx.owner(),
            &id,
            &OrderEventQuery {
                after_seq: 0,
                limit: Some(100),
            },
        )
        .unwrap();
    assert_eq!(
        full.events
            .iter()
            .filter(|event| event.kind == "comment_added")
            .count(),
        4
    );
    assert!(full.events.len() >= 6);
    assert!(!full.has_more);
    assert_eq!(
        fx.service
            .acknowledge_events(&fx.owner(), &id, 3, 1_700_500_010)
            .unwrap(),
        3
    );
    assert_eq!(
        fx.service
            .acknowledge_events(&fx.owner(), &id, 1, 1_700_500_011)
            .unwrap(),
        3
    );
    assert_eq!(
        fx.service
            .acknowledge_events(&fx.owner(), &id, 9999, 1_700_500_012)
            .unwrap(),
        full.next_cursor
    );
    assert_eq!(
        fx.service
            .events(
                &fx.owner(),
                &id,
                &OrderEventQuery {
                    after_seq: 0,
                    limit: None
                }
            )
            .unwrap()
            .acknowledged_seq,
        full.next_cursor
    );
    assert_eq!(
        fx.service
            .acknowledge_events(&fx.owner(), &id, -1, 1_700_500_013)
            .unwrap_err()
            .code(),
        "order_invalid_arguments"
    );
}
