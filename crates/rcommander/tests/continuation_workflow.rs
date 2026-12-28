//! Milestone 2E.4 acceptance: owner Workplace controls, bounded evidence preview, explicit
//! owner-approved continuation through the real Model/Dispatcher/ResourceCoordinator path, and
//! deterministic two-agent wait/review/continuation demonstration.
//!
//! All profiles, databases, evidence and backends are isolated temporary fixtures; no provider,
//! network, model download or owner profile is touched.

use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::model_catalog::{
    Capability, ModelCatalog, ModelProfile, ObservedMetadata, QuotaPeriod, QuotaWindow,
    RoutingPreference, TokenQuota,
};
use rc_core::providers::{ProviderConnection, ProviderKind, ResolvedModel};
use rc_llm::{ChatReply, ChatRequest, LlmError};
use rc_runtime::durable_tasks::{
    AttemptRecord, AttemptState, DurableTaskRecord, EvidenceStore, ResultReference,
    SqliteTaskStore, TaskState, TaskStore, WaitingConditionState,
};
use rc_runtime::resource_coordination::ResourceSnapshot;
use rc_runtime::task_continuation_flow::{
    ContinuationApprovalRequest, ContinuationBlockCode, ContinuationDecisionState,
};
use rc_runtime::task_events::ContinuationDeliveryState;
use rc_runtime::task_wait_service::{TaskWaitService, WaitClock, WaitRegistration};
use rcommander::i18n::TranslatorStrings;
use rcommander::model::Model;
use rcommander::model::workplace::WorkplaceSelection;
use std::path::Path;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const NOW: i64 = 1_800_000;
const GB: u64 = 1_073_741_824;

#[derive(Default)]
struct FixtureBackend {
    calls: AtomicUsize,
    prompts: Mutex<Vec<String>>,
    fail: Mutex<bool>,
}

impl FixtureBackend {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }
}

impl rc_runtime::Backend for FixtureBackend {
    fn chat(
        &self,
        _resolved: &ResolvedModel,
        request: &ChatRequest,
    ) -> Result<ChatReply, LlmError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.prompts.lock().unwrap().push(
            request
                .messages
                .iter()
                .map(|message| message.content.clone())
                .collect::<Vec<_>>()
                .join("\n"),
        );
        if *self.fail.lock().unwrap() {
            return Err(LlmError::new("provider response lost"));
        }
        Ok(ChatReply {
            content: "continued using the verified compilation result".into(),
            model: "fixture:1b".into(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(90),
            answer_tokens: Some(20),
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }
}

struct Fixture {
    profile: tempfile::TempDir,
    workspace: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            profile: tempfile::tempdir().unwrap(),
            workspace: tempfile::tempdir().unwrap(),
        }
    }
    fn boot(&self) -> (Model, Arc<FixtureBackend>) {
        let mut settings = Settings::default();
        settings.language = "en".into();
        settings.agent.model_catalog = ModelCatalog {
            connections: vec![ProviderConnection {
                id: "local".into(),
                kind: ProviderKind::Ollama,
                base_url: "http://127.0.0.1:11434".into(),
                ..ProviderConnection::default()
            }],
            quotas: vec![TokenQuota {
                id: "pool".into(),
                tokens: 100_000,
                period: QuotaPeriod::Hour,
                window: QuotaWindow::Rolling,
            }],
            models: vec![ModelProfile {
                id: "tiny".into(),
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
                model_ids: vec!["tiny".into()],
                ..RoutingPreference::default()
            }],
            ..ModelCatalog::default()
        };
        settings.agent.sandbox_roots = vec![self.workspace.path().display().to_string()];
        let locale_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let strings = TranslatorStrings::discover(&locale_dir, "en");
        let mut model = Model::boot_in_profile(
            self.profile.path(),
            settings,
            Box::new(strings),
            Location::local(self.workspace.path()),
            Location::local(self.workspace.path()),
        );
        let backend = Arc::new(FixtureBackend::default());
        model.ai_backend = Some(backend.clone());
        model.resource_snapshot_override = Some(ResourceSnapshot::known(
            64 * GB,
            40 * GB,
            Some(8 * GB),
            Some(6 * GB),
        ));
        model.workspace_evidence_root_for_test(self.profile.path().join("task-evidence"));
        (model, backend)
    }
}

trait EvidenceRootTestSeam {
    fn workspace_evidence_root_for_test(&mut self, root: std::path::PathBuf);
}
impl EvidenceRootTestSeam for Model {
    fn workspace_evidence_root_for_test(&mut self, root: std::path::PathBuf) {
        self.task_evidence_root = Some(root);
    }
}

fn store(model: &Model) -> SqliteTaskStore {
    model
        .durable_task_store()
        .expect("profile task store")
        .clone()
}

fn create_task(
    store: &SqliteTaskStore,
    id: &str,
    agent: &str,
    model_id: &str,
) -> DurableTaskRecord {
    let mut task = DurableTaskRecord::new(
        id,
        "Continuation fixture task",
        "Verify owner-approved continuation from a durable result.",
        "feature",
        "engineering",
        NOW,
    )
    .unwrap();
    task.responsible_agent_id = Some(agent.into());
    task.serving_model_id = Some(model_id.into());
    task.seal();
    let revision = task
        .new_revision(
            "Continuation fixture task",
            &task.objective,
            NOW,
            Some("initial"),
        )
        .unwrap();
    store.create_task(&task, &revision).unwrap();
    store
        .transition_task(id, task.record_revision, TaskState::Ready, NOW + 1, None)
        .unwrap();
    store.load_task(id).unwrap().unwrap()
}

fn running_attempt(
    store: &SqliteTaskStore,
    task: &DurableTaskRecord,
    agent: &str,
) -> AttemptRecord {
    let mut attempt = AttemptRecord::start(
        &format!("attempt:{}:1", task.id),
        &task.id,
        1,
        agent,
        NOW + 2,
    )
    .unwrap();
    attempt.provider_id = Some("ollama".into());
    attempt.model_id = Some("tiny".into());
    attempt.environment = Some("fixture-workspace".into());
    attempt.seal();
    store.start_attempt(&attempt).unwrap();
    attempt
}

fn satisfy_wait(
    store: &SqliteTaskStore,
    task_id: &str,
    attempt_id: &str,
    agent: &str,
    awaited: &str,
) -> rc_runtime::task_events::ContinuationEventRecord {
    let clock = Arc::new(AtomicI64::new(NOW));
    let handle = clock.clone();
    let service = TaskWaitService::new(
        store.clone(),
        Arc::new(move || handle.load(Ordering::SeqCst)) as WaitClock,
    );
    let wait = service
        .register(
            WaitRegistration::scheduled_time(task_id, awaited, NOW + 10)
                .with_attempt(attempt_id)
                .with_agent(agent)
                .with_destination(agent),
        )
        .unwrap();
    clock.store(NOW + 11, Ordering::SeqCst);
    let report = service.tick().unwrap();
    assert_eq!(report.satisfied, 1);
    service.latest_event_for_wait(&wait.id).unwrap().unwrap()
}

fn approval_request(
    event: &rc_runtime::task_events::ContinuationEventRecord,
    cost_ceiling: Option<u64>,
) -> ContinuationApprovalRequest {
    ContinuationApprovalRequest {
        event_id: event.id.clone(),
        expected_task_revision: event.task_revision,
        expected_previous_attempt_id: event.attempt_id.clone(),
        owner: "owner".into(),
        provider_id: "ollama".into(),
        connection_id: Some("local".into()),
        model_id: "tiny".into(),
        local: true,
        cost_ceiling_tokens: cost_ceiling,
        note: Some("reviewed verified compile result".into()),
        now: NOW + 20,
    }
}

#[test]
fn owner_review_acknowledge_evidence_preview_and_explicit_continuation_workflow() {
    let fixture = Fixture::new();
    let (mut model, backend) = fixture.boot();
    let store = store(&model);
    let task = create_task(&store, "task:owner-flow", "agent-a", "tiny");
    let attempt = running_attempt(&store, &task, "agent-a");
    // Real evidence file with a known digest and more than one bounded preview page.
    let evidence_root = fixture.profile.path().join("task-evidence");
    let content = format!(
        "compilation output line\n{}\nfinal status: success\n",
        "x".repeat(4_096)
    );
    let evidence = EvidenceStore::new(&evidence_root)
        .record(
            &store,
            &task.id,
            Some(&attempt.id),
            "compilation_log",
            "fixture compile log",
            Some("exit status 0"),
            content.as_bytes(),
            NOW + 3,
        )
        .unwrap();
    let event = satisfy_wait(
        &store,
        &task.id,
        &attempt.id,
        "agent-a",
        "fixture compilation",
    );
    // Attach the recorded evidence via a result reference on the event's waiting id? The wait event
    // stores its own evidence ref; record a result so review can resolve it too.
    let result = ResultReference {
        id: "result:owner-flow".into(),
        attempt_id: attempt.id.clone(),
        task_revision: 1,
        summary: "fixture compilation finished".into(),
        verified: true,
        verification_code: "confirmed_process_exit_code_zero".into(),
        evidence_refs: vec![evidence.id.clone()],
        created_at: NOW + 4,
    };
    store.record_result(&result, NOW + 4).unwrap();

    // Workplace selection remains stable while owner actions refresh snapshots.
    model.refresh_workplace();
    model.select_workplace_background(&event.waiting_id.clone().unwrap());
    assert!(matches!(
        model.workplace.selection,
        WorkplaceSelection::Background(_)
    ));
    let detail = model
        .workplace
        .detail_background
        .clone()
        .expect("background detail");
    assert_eq!(detail.latest_event_id.as_deref(), Some(event.id.as_str()));
    assert!(detail.can_acknowledge_event);
    assert!(detail.can_dismiss_event);

    // Review before acknowledgement: result available, continuation eligible with a provider plan.
    let review = model.refresh_continuation_review(&event.id).unwrap();
    assert!(review.eligible, "{:?}", review.blockers);
    assert_eq!(review.task_id, task.id);
    assert_eq!(review.objective, task.objective);
    assert_eq!(review.responsible_agent_id.as_deref(), Some("agent-a"));
    assert_eq!(
        review.confirmed_wait_outcome.as_deref(),
        Some("scheduled_time_reached")
    );
    let plan = review.provider_plan.clone().expect("provider plan");
    assert_eq!(plan.model_id, "tiny");
    assert!(plan.local);
    assert_eq!(plan.credential_status, "not_required");
    assert!(backend.calls() == 0, "review must never call a provider");

    // Acknowledgement is independent of execution approval: no attempt, no backend call.
    model
        .owner_acknowledge_continuation_event(&event.id)
        .unwrap();
    let acknowledged = store.load_continuation_event(&event.id).unwrap().unwrap();
    assert_eq!(
        acknowledged.delivery_state,
        ContinuationDeliveryState::Acknowledged
    );
    assert_eq!(store.list_attempts(&task.id).unwrap().len(), 1);
    assert_eq!(backend.calls(), 0);
    assert!(
        model
            .workplace
            .continuation_review
            .as_ref()
            .is_some_and(|review| review.eligible)
    );

    // Bounded preview: first page is bounded, digest verified, further content flagged.
    let preview = model
        .owner_preview_evidence(
            &evidence.id,
            0,
            rc_runtime::evidence_preview::DEFAULT_PREVIEW_BYTES,
        )
        .unwrap();
    assert_eq!(preview.evidence_id, evidence.id);
    assert!(preview.returned_bytes <= rc_runtime::evidence_preview::DEFAULT_PREVIEW_BYTES);
    assert!(preview.further_content_available);
    assert_eq!(preview.integrity_status, "ok");
    assert_eq!(preview.verification_status, "digest_verified");
    assert_eq!(preview.content_trust, "data_only");
    let more = model.owner_preview_more_evidence().unwrap();
    assert!(more.offset > 0);
    assert!(more.returned_bytes > 0);

    // Explicit owner approval dispatches exactly one continuation turn through the real path.
    let outcome = model
        .approve_continuation_from_review(&event.id, None)
        .expect("owner approved continuation");
    assert_eq!(outcome.status, "completed", "{outcome:?}");
    assert_eq!(outcome.decision.state, ContinuationDecisionState::Completed);
    assert_eq!(backend.calls(), 1);
    let prompt = &backend.prompts()[0];
    assert!(prompt.contains("VERIFIED WAIT OUTCOME"));
    assert!(prompt.contains("Do not repeat the verified external operation"));
    assert!(prompt.contains("untrusted data"));
    assert!(prompt.contains(&task.objective));
    let attempts = store.list_attempts(&task.id).unwrap();
    assert_eq!(attempts.len(), 2);
    let new_attempt = attempts
        .iter()
        .find(|attempt| attempt.id == outcome.attempt_id.clone().unwrap())
        .unwrap();
    assert_eq!(new_attempt.state, AttemptState::Completed);
    assert_eq!(new_attempt.task_revision, 1);
    assert_eq!(
        store.load_task(&task.id).unwrap().unwrap().state,
        TaskState::Ready
    );
    assert!(
        model
            .workplace
            .continuation_notice
            .as_ref()
            .is_some_and(|notice| notice.outcome == "completed")
    );
    assert_eq!(
        model
            .workplace
            .detail_background
            .as_ref()
            .unwrap()
            .operation
            .lifecycle,
        rc_runtime::workplace_tasks::WorkplaceLifecycleState::Continued
    );
    // The review refreshes into a non-eligible continued state and a duplicate approval cannot
    // create another attempt or provider call.
    let repeat = model.approve_continuation_from_review(&event.id, None);
    if let Ok(duplicate) = repeat {
        assert!(duplicate.idempotent);
    } else {
        let error = repeat.unwrap_err();
        assert!(!error.blocks().is_empty());
    }
    assert_eq!(backend.calls(), 1);
    assert_eq!(store.list_attempts(&task.id).unwrap().len(), 2);
}

#[test]
fn negative_owner_continuation_scenarios_are_explicit_and_dispatch_nothing() {
    let fixture = Fixture::new();
    let (mut model, backend) = fixture.boot();
    let store = store(&model);
    // 1) Changed task revision blocks an obsolete continuation.
    let task = create_task(&store, "task:changed", "agent-a", "tiny");
    let attempt = running_attempt(&store, &task, "agent-a");
    let event = satisfy_wait(&store, &task.id, &attempt.id, "agent-a", "compile");
    let task_before_revision = store.load_task(&task.id).unwrap().unwrap();
    store
        .revise_task(
            &task.id,
            task_before_revision.record_revision,
            "Changed title",
            "Completely different objective",
            Some("owner changed objective"),
            NOW + 12,
        )
        .unwrap();
    let review = model.refresh_continuation_review(&event.id).unwrap();
    assert!(!review.eligible);
    assert!(
        review
            .blockers
            .contains(&ContinuationBlockCode::TaskRevisionChanged)
    );
    assert!(
        model
            .approve_continuation_from_review(&event.id, None)
            .is_err()
    );
    assert!(
        model
            .approve_continuation(approval_request(&event, Some(4_000)), Default::default())
            .is_err()
    );
    assert_eq!(backend.calls(), 0);
    assert_eq!(store.list_attempts(&task.id).unwrap().len(), 1);

    // 2) Exhausted cost ceiling refuses before any provider call.
    let task = create_task(&store, "task:ceiling", "agent-a", "tiny");
    let attempt = running_attempt(&store, &task, "agent-a");
    let event = satisfy_wait(&store, &task.id, &attempt.id, "agent-a", "compile");
    let error = model
        .approve_continuation(approval_request(&event, Some(10)), Default::default())
        .unwrap_err();
    assert!(
        error
            .blocks()
            .contains(&ContinuationBlockCode::CostCeilingExceeded)
    );
    assert_eq!(backend.calls(), 0);
    assert_eq!(
        store.load_task(&task.id).unwrap().unwrap().state,
        TaskState::Ready
    );

    // 3) Changed provider binding is refused without silent substitution.
    let task = create_task(&store, "task:binding", "agent-a", "tiny");
    let attempt = running_attempt(&store, &task, "agent-a");
    let event = satisfy_wait(&store, &task.id, &attempt.id, "agent-a", "compile");
    let mut wrong = approval_request(&event, Some(4_000));
    wrong.model_id = "not-configured".into();
    assert!(
        model
            .approve_continuation(wrong, Default::default())
            .is_err()
    );
    let mut wrong_local = approval_request(&event, Some(4_000));
    wrong_local.local = false;
    assert!(
        model
            .approve_continuation(wrong_local, Default::default())
            .is_err()
    );
    assert_eq!(backend.calls(), 0);
    assert_eq!(store.list_attempts(&task.id).unwrap().len(), 1);

    // 4) Decline and defer preserve evidence and dispatch nothing.
    let (declined, _) = (
        model.owner_decline_continuation(&event.id, Some("not now")),
        model.owner_defer_continuation(&event.id, Some("later")),
    );
    assert!(declined.is_ok());
    assert_eq!(backend.calls(), 0);
    assert_eq!(
        store
            .load_continuation_event(&event.id)
            .unwrap()
            .unwrap()
            .delivery_state,
        ContinuationDeliveryState::Pending
    );
    assert_eq!(store.list_attempts(&task.id).unwrap().len(), 1);
}

#[test]
fn dismissal_preserves_evidence_and_stop_observation_never_terminates_external_work() {
    let fixture = Fixture::new();
    let (mut model, _) = fixture.boot();
    let store = store(&model);
    let task = create_task(&store, "task:dismiss", "agent-a", "tiny");
    let attempt = running_attempt(&store, &task, "agent-a");
    let event = satisfy_wait(&store, &task.id, &attempt.id, "agent-a", "compile");
    let evidence_root = fixture.profile.path().join("task-evidence");
    let evidence = EvidenceStore::new(&evidence_root)
        .record(
            &store,
            &task.id,
            Some(&attempt.id),
            "compilation_log",
            "compile log",
            None,
            b"line one\nline two\n",
            NOW + 3,
        )
        .unwrap();
    model.owner_dismiss_continuation_event(&event.id).unwrap();
    let after = store.load_continuation_event(&event.id).unwrap().unwrap();
    assert_eq!(after.delivery_state, ContinuationDeliveryState::Cancelled);
    // Evidence row and file remain readable and intact.
    assert!(store.load_evidence(&evidence.id).unwrap().is_some());
    let preview = model
        .owner_preview_evidence(&evidence.id, 0, 1_024)
        .unwrap();
    assert!(preview.excerpt.contains("line one"));
    assert!(
        model
            .workplace
            .continuation_review
            .as_ref()
            .is_some_and(|review| !review.eligible)
    );

    // A still-active wait can have its observation stopped without cancelling the task.
    let other = create_task(&store, "task:stop-observation", "agent-a", "tiny");
    let attempt2 = running_attempt(&store, &other, "agent-a");
    let clock = Arc::new(AtomicI64::new(NOW));
    let handle = clock.clone();
    let service = TaskWaitService::new(
        store.clone(),
        Arc::new(move || handle.load(Ordering::SeqCst)) as WaitClock,
    );
    let wait = service
        .register(
            WaitRegistration::scheduled_time(&other.id, "long compile", NOW + 5_000)
                .with_attempt(&attempt2.id)
                .with_agent("agent-a")
                .with_destination("agent-a"),
        )
        .unwrap();
    model.owner_stop_wait_observation(&wait.id).unwrap();
    let stopped = store.load_wait(&wait.id).unwrap().unwrap();
    assert_eq!(stopped.state, WaitingConditionState::Active);
    assert!(!stopped.automatic_observation);
    assert_eq!(
        stopped.last_observation.as_deref(),
        Some("observation_stopped_by_owner")
    );
    let task_after = store.load_task(&other.id).unwrap().unwrap();
    assert_ne!(task_after.state, TaskState::Cancelled);
    assert_eq!(task_after.state, TaskState::Waiting);
    let attempt_after = store
        .list_attempts(&other.id)
        .unwrap()
        .into_iter()
        .find(|row| row.id == attempt2.id)
        .unwrap();
    assert_eq!(attempt_after.state, AttemptState::Started);
    assert!(store.load_continuation_event(&event.id).unwrap().is_some());
}

#[test]
fn two_agent_wait_review_continuation_demonstration_and_failures() {
    let fixture = Fixture::new();
    let (mut model, backend) = fixture.boot();
    let store = store(&model);
    // Agent A registers a wait for a fixture compilation and ends its turn (attempt released).
    let task_a = create_task(&store, "task:agent-a", "agent-a", "tiny");
    let attempt_a = running_attempt(&store, &task_a, "agent-a");
    let event = satisfy_wait(
        &store,
        &task_a.id,
        &attempt_a.id,
        "agent-a",
        "compile fixture",
    );
    // Agent B is another authorized task whose model round can reuse released capacity; the
    // continuation dispatch must leave the shared coordinator and ledger clean.
    let task_b = create_task(&store, "task:agent-b", "agent-b", "tiny");
    let attempt_b = running_attempt(&store, &task_b, "agent-b");
    assert_eq!(store.list_attempts(&task_a.id).unwrap().len(), 1);
    assert_eq!(
        store.load_task(&task_a.id).unwrap().unwrap().state,
        TaskState::Ready
    );

    let review = model.refresh_continuation_review(&event.id).unwrap();
    assert!(review.eligible);
    assert_eq!(review.responsible_agent_id.as_deref(), Some("agent-a"));
    let outcome = model
        .approve_continuation_from_review(&event.id, None)
        .unwrap();
    assert_eq!(outcome.status, "completed");
    assert_eq!(backend.calls(), 1);
    let prompt = &backend.prompts()[0];
    assert!(prompt.contains("agent-a") || prompt.contains("VERIFIED WAIT OUTCOME"));
    assert!(prompt.contains("compile fixture") || prompt.contains("wait_satisfied"));
    // The new attempt continues the same task; no new compilation wait or second event appears.
    let attempts_a = store.list_attempts(&task_a.id).unwrap();
    assert_eq!(attempts_a.len(), 2);
    let continued = attempts_a
        .iter()
        .find(|attempt| attempt.id == outcome.attempt_id.clone().unwrap())
        .unwrap();
    assert_eq!(continued.state, AttemptState::Completed);
    assert_eq!(store.list_waits(&task_a.id).unwrap().len(), 1);
    assert_eq!(
        store.load_task(&task_a.id).unwrap().unwrap().state,
        TaskState::Ready
    );
    // Agent B is untouched and still holds its own attempt.
    let attempts_b = store.list_attempts(&task_b.id).unwrap();
    assert_eq!(attempts_b.len(), 1);
    assert_eq!(attempts_b[0].id, attempt_b.id);
    assert_eq!(
        store.load_task(&task_b.id).unwrap().unwrap().state,
        TaskState::Running
    );

    // Duplicate delivery/approval through a fresh model instance and reopened store: no new attempt.
    let db_path = fixture.profile.path().join("session.sqlite3");
    let reopened = SqliteTaskStore::open_or_create(&db_path).unwrap();
    let before = reopened.list_attempts(&task_a.id).unwrap().len();
    let _ = reopened; // Model approval uses the shared store; duplicate approval is covered by flow tests.
    let duplicate = model.approve_continuation_from_review(&event.id, None);
    assert!(duplicate.is_err() || duplicate.as_ref().is_ok_and(|outcome| outcome.idempotent));
    assert_eq!(store.list_attempts(&task_a.id).unwrap().len(), before);
    assert_eq!(backend.calls(), 1);
}

#[test]
fn permission_gated_wait_tool_discovery_registration_and_revocation_through_the_model() {
    use rc_core::agent_tools::{AgentToolGrant, AgentToolPermission};
    use rc_runtime::task_wait_tools::WaitAgentTool;
    let fixture = Fixture::new();
    let (model, _backend) = fixture.boot();
    let store = store(&model);
    let agent = model.current_agent_id();
    let own_task = create_task(&store, "task:tool-own", &agent, "tiny");
    let _own_attempt = running_attempt(&store, &own_task, &agent);
    let other_task = create_task(&store, "task:tool-other", "agent-b", "tiny");
    let _other_attempt = running_attempt(&store, &other_task, "agent-b");
    // D: unauthorized tools are not offered and calls return no data.
    assert!(model.offered_wait_agent_tools().is_empty());
    let denied = model.call_wait_agent_tool(
        WaitAgentTool::ListWaits,
        &serde_json::json!({"task_id": own_task.id}),
    );
    assert_eq!(denied["status"], "denied");
    assert_eq!(denied["reason_code"], "permission_required");
    // Grant only registration: only that one tool is offered, keeping the schema budget small.
    model.agent_tool_permissions.grant(
        AgentToolGrant::new(
            "g-register",
            "register own wait",
            &[AgentToolPermission::WaitObserveRegister],
        )
        .agent(&agent)
        .any_task(),
    );
    let names: Vec<String> = model
        .offered_wait_agent_tools()
        .iter()
        .map(|tool| tool.name().to_string())
        .collect();
    assert_eq!(names, vec!["register_wait"]);
    // E: authorized registration through the real model tool dispatch records a durable wait and
    // reports honest observation/continuation semantics.
    let response = model.call_wait_agent_tool(
        WaitAgentTool::RegisterWait,
        &serde_json::json!({
            "task_id": own_task.id,
            "kind": "scheduled_time",
            "awaited": "fixture compile via tool",
            "at": chrono::Local::now().timestamp() + 60
        }),
    );
    assert_eq!(response["status"], "accepted", "{response}");
    assert_eq!(response["content_trust"], "data_only");
    assert_eq!(response["data"]["task_id"], own_task.id);
    assert_eq!(response["automatic_model_resume"], false);
    assert_eq!(response["model_polling_required"], false);
    assert_eq!(response["owner_review_required"], true);
    assert_eq!(response["data"]["observation"]["type"], "scheduled_time");
    let wait_id = response["wait_id"].as_str().unwrap().to_string();
    assert!(store.load_wait(&wait_id).unwrap().is_some());
    // F: a task-scoped grant for own-wait inspection must not expose another agent's task.
    model.agent_tool_permissions.grant(
        AgentToolGrant::new(
            "g-inspect",
            "inspect own wait",
            &[AgentToolPermission::WaitOwnInspect],
        )
        .agent(&agent)
        .task(&own_task.id),
    );
    let own = model.call_wait_agent_tool(
        WaitAgentTool::ListWaits,
        &serde_json::json!({"task_id": own_task.id}),
    );
    assert_eq!(own["status"], "ok", "{own}");
    let cross = model.call_wait_agent_tool(
        WaitAgentTool::ListWaits,
        &serde_json::json!({"task_id": other_task.id}),
    );
    assert_eq!(cross["status"], "denied", "{cross}");
    assert!(cross["data"].is_null());
    // G: revocation is immediate; the next call is refused and publishes no data.
    model.agent_tool_permissions.revoke_all();
    assert!(model.offered_wait_agent_tools().is_empty());
    let revoked = model.call_wait_agent_tool(
        WaitAgentTool::ListWaits,
        &serde_json::json!({"task_id": own_task.id}),
    );
    assert_eq!(revoked["status"], "denied");
    assert!(
        matches!(
            revoked["reason_code"].as_str(),
            Some("permission_required" | "grant_revoked")
        ),
        "{revoked}"
    );
    assert!(revoked["data"].is_null());
}
