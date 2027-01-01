use super::*;
use crate::durable_tasks::SqliteTaskStore;
use crate::orders::{CreateOrderRequest, InviteParticipantRequest, OrderRole, OrderService};
use crate::session_store::{SESSION_DATABASE_FILE, profile_identity};
use rc_core::agent_tools::AgentToolPermission;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

struct Fixture {
    _dir: tempfile::TempDir,
    workspace: PathBuf,
    service: AgentActivityService,
    owner: RoutingAuthorization,
    agent: RoutingAuthorization,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        let profile_id = profile_identity(&profile);
        let store =
            SqliteTaskStore::open_for_profile(profile.join(SESSION_DATABASE_FILE), &profile_id)
                .unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let service = AgentActivityService::new(store, profile_id, Some(dir.path().join("orders")))
            .with_operation_timeout_ms(8_000);
        let owner = RoutingAuthorization::owner();
        let mut granted = BTreeSet::new();
        granted.insert(AgentToolPermission::ProviderActiveOperation);
        let agent = RoutingAuthorization::external("agent:qwen", granted);
        Self {
            _dir: dir,
            workspace,
            service,
            owner,
            agent,
        }
    }

    fn request(&self, operation: &str, now: i64) -> AgentActivityProcess {
        self.service
            .request_local_developer_operation(
                &self.agent,
                LocalDeveloperRequest {
                    agent_id: "agent:qwen".into(),
                    objective: "Check the local Rust toolchain".into(),
                    operation: operation.into(),
                    workspace: self.workspace.clone(),
                    order_id: None,
                    assignment_revision: None,
                },
                now,
            )
            .unwrap()
    }
}

fn wait_terminal(service: &AgentActivityService, id: &str) -> AgentActivityProcess {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let record = service.load_process(id).unwrap().unwrap();
        if record.state.is_terminal() {
            return record;
        }
        assert!(
            Instant::now() < deadline,
            "process {id} did not finish: {record:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn permission_denial_and_unavailable_optional_dependency_never_spawn_anything() {
    let fx = Fixture::new();
    let now = 1_950_000_000;
    let pending = fx.request("rustc_version", now);
    assert_eq!(pending.state, ActivityState::WaitingForPermission);
    assert_eq!(pending.output_mode, ActivityOutputMode::StreamedOutput);
    let permission = pending.pending_permission.as_ref().unwrap();
    assert_eq!(permission.operation, "rustc_version");
    assert!(permission.command_preview.contains("rustc --version"));
    assert!(pending.pid.is_none());
    let events = fx.service.list_events(&pending.id, None, 100).unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.stream == ActivityStream::Permission)
    );
    assert!(
        !events
            .iter()
            .any(|event| event.stream == ActivityStream::Stdout)
    );
    // Only the owner can answer the permission dialog.
    assert_eq!(
        fx.service
            .resolve_permission(&fx.agent, &pending.id, true, now + 1)
            .unwrap_err()
            .code(),
        "owner_approval_required"
    );
    // Denial is respected and no process is spawned.
    let denied = fx
        .service
        .resolve_permission(&fx.owner, &pending.id, false, now + 2)
        .unwrap();
    assert_eq!(denied.state, ActivityState::Cancelled);
    assert_eq!(denied.error_code.as_deref(), Some("permission_denied"));
    assert!(denied.pid.is_none());
    let events = fx.service.list_events(&pending.id, None, 100).unwrap();
    assert!(events.iter().any(
        |event| event.stream == ActivityStream::Permission && event.text == "permission_denied"
    ));
    assert!(
        !events
            .iter()
            .any(|event| event.stream == ActivityStream::Stdout)
    );
    // A missing optional dependency is recorded honestly, not fabricated as terminal output.
    let missing = fx.request("python_version", now + 3);
    assert_eq!(missing.state, ActivityState::Failed);
    assert_eq!(missing.output_mode, ActivityOutputMode::EventsOnly);
    assert_eq!(
        missing.error_code.as_deref(),
        Some("operation_unavailable:python_version")
    );
    let events = fx.service.list_events(&missing.id, None, 100).unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.stream == ActivityStream::Error)
    );
    // The agent can continue independently with an authorized alternative.
    let alternative = fx.request("rustc_version", now + 4);
    assert_eq!(alternative.state, ActivityState::WaitingForPermission);
    // Missing permission / wrong identity are refused before any record is created.
    let no_permission = RoutingAuthorization::external("agent:qwen", BTreeSet::new());
    assert_eq!(
        fx.service
            .request_local_developer_operation(
                &no_permission,
                LocalDeveloperRequest {
                    agent_id: "agent:qwen".into(),
                    objective: "Check toolchain".into(),
                    operation: "rustc_version".into(),
                    workspace: fx.workspace.clone(),
                    order_id: None,
                    assignment_revision: None,
                },
                now + 5,
            )
            .unwrap_err()
            .code(),
        "activity_permission_required"
    );
    assert_eq!(
        fx.service
            .request_local_developer_operation(
                &fx.agent,
                LocalDeveloperRequest {
                    agent_id: "agent:other".into(),
                    objective: "Impersonate".into(),
                    operation: "rustc_version".into(),
                    workspace: fx.workspace.clone(),
                    order_id: None,
                    assignment_revision: None,
                },
                now + 5,
            )
            .unwrap_err()
            .code(),
        "activity_identity_mismatch"
    );
    let revoked = Arc::new(AtomicBool::new(true));
    let revoked_auth = fx.agent.clone().with_revocation(revoked);
    assert_eq!(
        fx.service
            .request_local_developer_operation(
                &revoked_auth,
                LocalDeveloperRequest {
                    agent_id: "agent:qwen".into(),
                    objective: "Revoked".into(),
                    operation: "rustc_version".into(),
                    workspace: fx.workspace.clone(),
                    order_id: None,
                    assignment_revision: None,
                },
                now + 6,
            )
            .unwrap_err()
            .code(),
        "authorization_revoked"
    );
}

#[test]
fn approved_local_developer_operation_runs_real_process_and_streams_bounded_output() {
    let fx = Fixture::new();
    let now = 1_950_001_000;
    let pending = fx.request("rustc_version", now);
    let approved = fx
        .service
        .resolve_permission(&fx.owner, &pending.id, true, now + 1)
        .unwrap();
    assert_eq!(approved.state, ActivityState::Running);
    let finished = wait_terminal(&fx.service, &pending.id);
    assert_eq!(
        finished.state,
        ActivityState::Completed,
        "record={finished:?}"
    );
    assert_eq!(finished.exit_code, Some(0));
    assert!(finished.pid.is_some());
    assert!(finished.verify_digest());
    let summary = finished.result_summary.as_deref().unwrap_or("");
    assert!(
        summary.to_lowercase().contains("rustc"),
        "summary={summary}"
    );
    let events = fx.service.list_events(&pending.id, None, 400).unwrap();
    assert!(events.len() <= MAX_ACTIVITY_EVENTS_PER_PROCESS as usize);
    assert!(
        events
            .iter()
            .any(|event| event.stream == ActivityStream::Stdout
                && event.text.to_lowercase().contains("rustc"))
    );
    assert!(
        events
            .iter()
            .any(|event| event.stream == ActivityStream::Result)
    );
    assert!(
        events
            .iter()
            .any(|event| event.stream == ActivityStream::State && event.text == "completed")
    );
    assert!(
        events
            .iter()
            .all(|event| event.text.chars().count() <= MAX_ACTIVITY_EVENT_CHARS)
    );
    // Pagination by sequence returns only newer events.
    let newer = fx
        .service
        .list_events(&pending.id, Some(events[0].seq), 3)
        .unwrap();
    assert!(newer.len() <= 3);
    assert!(newer.iter().all(|event| event.seq > events[0].seq));
    // Activity list shows the identifiable agent and its state.
    let listed = fx.service.list_processes().unwrap();
    assert!(
        listed
            .iter()
            .any(|row| row.id == pending.id && row.agent_id == "agent:qwen")
    );
}

#[test]
fn observed_operations_declare_events_only_or_final_result_only_without_fabricating_output() {
    let fx = Fixture::new();
    let now = 1_950_002_000;
    let events_only = fx
        .service
        .record_observed_operation(
            &fx.owner,
            ObservedOperationRequest {
                agent_id: "agent:astra".into(),
                objective: "Durable task activity".into(),
                output_mode: ActivityOutputMode::EventsOnly,
                order_id: None,
                source: "durable_task_event".into(),
            },
            now,
        )
        .unwrap();
    assert_eq!(events_only.output_mode, ActivityOutputMode::EventsOnly);
    assert_eq!(
        events_only.output_mode.limitation_key(),
        "activity.output_mode.events_only_note"
    );
    let events = fx.service.list_events(&events_only.id, None, 100).unwrap();
    assert!(
        events
            .iter()
            .all(|event| event.stream != ActivityStream::Stdout)
    );
    assert!(
        events
            .iter()
            .any(|event| event.text.contains("output_mode=events_only"))
    );
    let final_only = fx
        .service
        .record_observed_operation(
            &fx.owner,
            ObservedOperationRequest {
                agent_id: "agent:astra".into(),
                objective: "Final result only".into(),
                output_mode: ActivityOutputMode::FinalResultOnly,
                order_id: None,
                source: "final_result".into(),
            },
            now + 1,
        )
        .unwrap();
    assert_eq!(final_only.output_mode, ActivityOutputMode::FinalResultOnly);
    let events = fx.service.list_events(&final_only.id, None, 100).unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.text.contains("output_mode=final_result_only"))
    );
    // Observed operations never claim streamed output even if asked.
    let coerced = fx
        .service
        .record_observed_operation(
            &fx.owner,
            ObservedOperationRequest {
                agent_id: "agent:astra".into(),
                objective: "Requested stream".into(),
                output_mode: ActivityOutputMode::StreamedOutput,
                order_id: None,
                source: "durable_task_event".into(),
            },
            now + 2,
        )
        .unwrap();
    assert_eq!(coerced.output_mode, ActivityOutputMode::EventsOnly);
}

#[test]
fn waiting_states_resume_reconcile_and_are_isolated_per_authorized_order() {
    let fx = Fixture::new();
    let now = 1_950_003_000;
    // Two orders for different customers, each with its own participant.
    let orders = OrderService::new(fx.service.store().clone(), fx._dir.path().join("orders"));
    let customer_a = orders
        .create_order(
            &OrderActor::owner(),
            CreateOrderRequest {
                requester_id: Some("customer-a".into()),
                title: "Customer A".into(),
                description: "Order A".into(),
                assignment: "Work A".into(),
                acceptance_criteria: vec!["Result A".into()],
            },
            now,
        )
        .unwrap();
    let customer_b = orders
        .create_order(
            &OrderActor::owner(),
            CreateOrderRequest {
                requester_id: Some("customer-b".into()),
                title: "Customer B".into(),
                description: "Order B".into(),
                assignment: "Work B".into(),
                acceptance_criteria: vec!["Result B".into()],
            },
            now + 1,
        )
        .unwrap();
    let _ = orders.invite_participant(
        &OrderActor::owner(),
        &customer_a.order.id,
        InviteParticipantRequest {
            principal_id: "agent:qwen".into(),
            role: OrderRole::Worker,
            capabilities: None,
        },
        now + 2,
    );
    // The agent can request an activity in its own order...
    let allowed = fx
        .service
        .request_local_developer_operation(
            &fx.agent,
            LocalDeveloperRequest {
                agent_id: "agent:qwen".into(),
                objective: "Inspect customer A workspace".into(),
                operation: "rustc_version".into(),
                workspace: fx.workspace.clone(),
                order_id: Some(customer_a.order.id.clone()),
                assignment_revision: None,
            },
            now + 3,
        )
        .unwrap();
    assert_eq!(
        allowed.order_id.as_deref(),
        Some(customer_a.order.id.as_str())
    );
    // ...but not in another customer's order.
    assert_eq!(
        fx.service
            .request_local_developer_operation(
                &fx.agent,
                LocalDeveloperRequest {
                    agent_id: "agent:qwen".into(),
                    objective: "Inspect customer B workspace".into(),
                    operation: "rustc_version".into(),
                    workspace: fx.workspace.clone(),
                    order_id: Some(customer_b.order.id.clone()),
                    assignment_revision: None,
                },
                now + 4,
            )
            .unwrap_err()
            .code(),
        "order_scope_not_authorized"
    );
    // Waiting states are visible and independent; pausing one leaves the other unchanged.
    let second = fx.request("cargo_version", now + 5);
    let paused = fx
        .service
        .set_waiting_state(
            &fx.owner,
            &allowed.id,
            ActivityState::WaitingForDependency,
            Some("depends on task:alpha"),
            now + 6,
        )
        .unwrap();
    assert_eq!(paused.state, ActivityState::WaitingForDependency);
    assert_eq!(
        paused.waiting_reason.as_deref(),
        Some("depends on task:alpha")
    );
    let still_waiting = fx.service.load_process(&second.id).unwrap().unwrap();
    assert_eq!(still_waiting.state, ActivityState::WaitingForPermission);
    let for_user = fx
        .service
        .set_waiting_state(
            &fx.owner,
            &second.id,
            ActivityState::WaitingForUserAnswer,
            Some("Which toolchain should be used?"),
            now + 7,
        )
        .unwrap();
    assert_eq!(for_user.state, ActivityState::WaitingForUserAnswer);
    let resumed = fx
        .service
        .resume_process(&fx.owner, &second.id, now + 8)
        .unwrap();
    assert_eq!(resumed.state, ActivityState::Running);
    // Restart reconciliation never presents a stale live process as running.
    let reconciled = fx.service.reconcile_interrupted(now + 9).unwrap();
    assert!(reconciled >= 1);
    let after = fx.service.load_process(&second.id).unwrap().unwrap();
    assert_eq!(after.state, ActivityState::Paused);
    assert_eq!(after.waiting_reason.as_deref(), Some("runtime_restarted"));
    // Closing/cancelling a terminal process is a no-op (close-view is a UI concern; cancel is explicit).
    let cancelled = fx
        .service
        .cancel_process(&fx.owner, &second.id, now + 10)
        .unwrap();
    assert_eq!(cancelled.state, ActivityState::Cancelled);
    let terminal = fx
        .service
        .cancel_process(&fx.owner, &second.id, now + 11)
        .unwrap();
    assert_eq!(terminal.state, ActivityState::Cancelled);
}
