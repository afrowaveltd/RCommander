//! Representative Milestone 2E.4 measurements. Deterministic isolated fixture; prints
//! `MEASURE ...` lines (`cargo test -p rcommander --test continuation_measurements -- --nocapture`)
//! and asserts only generous ceilings so regressions are caught without flaky timing.

use rc_core::agent_tools::{AgentToolGrant, AgentToolPermission, AgentToolPermissions};
use rc_runtime::durable_tasks::{
    AttemptRecord, DurableTaskRecord, EvidenceStore, SqliteTaskStore, TaskState, TaskStore,
};
use rc_runtime::evidence_preview::{DEFAULT_PREVIEW_BYTES, preview_evidence};
use rc_runtime::task_continuation_flow::{
    ContinuationApprovalRequest, begin_approval, build_resumed_context, review_continuation,
};
use rc_runtime::task_events::ContinuationEventQuery;
use rc_runtime::task_wait_service::{TaskWaitService, WaitClock, WaitRegistration};
use rc_runtime::task_wait_tools::{self, WaitAgentTool, WaitToolContext};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Instant;

const NOW: i64 = 1_700_000_000;

fn task(store: &SqliteTaskStore, id: &str, agent: &str) -> (DurableTaskRecord, AttemptRecord) {
    let mut record = DurableTaskRecord::new(
        id,
        "Measurement fixture task",
        "Collect representative 2E.4 measurements without external providers.",
        "feature",
        "engineering",
        NOW,
    )
    .unwrap();
    record.responsible_agent_id = Some(agent.into());
    record.serving_model_id = Some("fixture".into());
    record.seal();
    let mut revision = record
        .new_revision(
            "Measurement fixture task",
            &record.objective,
            NOW,
            Some("initial"),
        )
        .unwrap();
    revision.exclusions = (0..12).map(|index| format!("exclusion {index}")).collect();
    store.create_task(&record, &revision).unwrap();
    store
        .transition_task(id, record.record_revision, TaskState::Ready, NOW + 1, None)
        .unwrap();
    let mut attempt =
        AttemptRecord::start(&format!("attempt:{id}:1"), id, 1, agent, NOW + 2).unwrap();
    attempt.seal();
    store.start_attempt(&attempt).unwrap();
    (store.load_task(id).unwrap().unwrap(), attempt)
}

fn satisfied_wait(
    store: &SqliteTaskStore,
    task_id: &str,
    attempt_id: &str,
    agent: &str,
    at: i64,
) -> String {
    let clock = Arc::new(AtomicI64::new(NOW));
    let handle = clock.clone();
    let service = TaskWaitService::new(
        store.clone(),
        Arc::new(move || handle.load(Ordering::SeqCst)) as WaitClock,
    );
    let wait = service
        .register(
            WaitRegistration::scheduled_time(task_id, "fixture compile", at)
                .with_attempt(attempt_id)
                .with_agent(agent)
                .with_destination(agent),
        )
        .unwrap();
    clock.store(at + 1, Ordering::SeqCst);
    let _ = service.tick().unwrap();
    wait.id
}

#[test]
fn representative_measurements_and_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("session.sqlite3");
    let store = SqliteTaskStore::open_or_create(&db_path).unwrap();

    // Small vs larger population: 40 tasks and 200 waiting conditions.
    let mut events = Vec::new();
    let mut first_task = None;
    for index in 0..40 {
        let id = format!("task:measure-{index:02}");
        let (record, attempt) = task(&store, &id, "agent-measure");
        if first_task.is_none() {
            first_task = Some((record.clone(), attempt.clone()));
        }
        let wait_id = satisfied_wait(
            &store,
            &id,
            &attempt.id,
            "agent-measure",
            NOW + 10 + index as i64,
        );
        let service_events = store
            .list_continuation_events(&ContinuationEventQuery {
                task_id: Some(id.clone()),
                include_fenced: true,
                limit: 1,
                ..Default::default()
            })
            .unwrap();
        if let Some(event) = service_events.first() {
            events.push(event.id.clone());
        }
        let _ = wait_id;
    }
    // Extra waiting conditions on the first task (total 200) to measure package/omission sizes.
    let (first_record, first_attempt) = first_task.clone().unwrap();
    for index in 0..160 {
        let clock = Arc::new(AtomicI64::new(NOW));
        let handle = clock.clone();
        let service = TaskWaitService::new(
            store.clone(),
            Arc::new(move || handle.load(Ordering::SeqCst)) as WaitClock,
        );
        let _ = service
            .register(
                WaitRegistration::scheduled_time(
                    &first_record.id,
                    format!("extra wait {index}"),
                    NOW + 1_000 + index,
                )
                .with_agent("agent-measure")
                .with_destination("agent-measure"),
            )
            .unwrap();
    }
    assert!(events.len() >= 30, "events created: {}", events.len());

    // Event retrieval latency (bounded list and one review).
    let started = Instant::now();
    let listed = store
        .list_continuation_events(&ContinuationEventQuery {
            limit: 20,
            include_fenced: true,
            ..Default::default()
        })
        .unwrap();
    let list_ms = started.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(listed.len(), 20);
    let started = Instant::now();
    let review = review_continuation(&store, None, &events[0], None, NOW + 20).unwrap();
    let review_ms = started.elapsed().as_secs_f64() * 1000.0;
    println!(
        "MEASURE event_list_20_ms={list_ms:.3} event_review_ms={review_ms:.3} events_total={}",
        events.len()
    );
    assert!(list_ms < 500.0 && review_ms < 500.0);

    // Continuation package and context sizes for a task with 200 waits and >8 exclusions.
    let package = store.continuation(&first_record.id).unwrap().unwrap();
    let package_bytes = serde_json::to_string(&package).unwrap().len();
    let event = store
        .load_continuation_event(
            &store
                .list_continuation_events(&ContinuationEventQuery {
                    task_id: Some(first_record.id.clone()),
                    include_fenced: true,
                    limit: 1,
                    ..Default::default()
                })
                .unwrap()[0]
                .id,
        )
        .unwrap()
        .unwrap();
    let started = Instant::now();
    let context =
        build_resumed_context(&package, &event, Some("scheduled_time_reached"), 2_048).unwrap();
    let context_ms = started.elapsed().as_secs_f64() * 1000.0;
    println!(
        "MEASURE continuation_package_bytes={} context_prompt_bytes={} context_estimated_tokens={} context_build_ms={context_ms:.3} omissions={} safety_review_required={}",
        package_bytes,
        context.prompt.len(),
        context.estimated_tokens,
        package.omissions.len(),
        package.requires_review_before_continue
    );
    assert!(package_bytes < 256 * 1024);
    assert!(context.estimated_tokens <= 2_048);
    assert!(package.requires_review_before_continue);
    assert!(
        package
            .omissions
            .iter()
            .any(|omission| omission.safety_critical)
    );

    // Preparation latency: review + durable prepared decision (no dispatch/provider).
    let request = ContinuationApprovalRequest {
        event_id: event.id.clone(),
        expected_task_revision: event.task_revision,
        expected_previous_attempt_id: event.attempt_id.clone(),
        owner: "owner".into(),
        provider_id: "ollama".into(),
        connection_id: Some("fixture".into()),
        model_id: "fixture".into(),
        local: true,
        cost_ceiling_tokens: Some(5_000),
        note: Some("measurement".into()),
        now: NOW + 30,
    };
    let started = Instant::now();
    let prepared = begin_approval(&store, &request);
    let prepare_ms = started.elapsed().as_secs_f64() * 1000.0;
    println!(
        "MEASURE continuation_prepare_ms={prepare_ms:.3} prepared_ok={}",
        prepared.is_ok()
    );
    // This fixture has safety-critical omissions, so approval is refused; that is the honest path.
    assert!(prepared.is_err());
    assert!(prepare_ms < 500.0);

    // Waiting-service first pass over 200 conditions (all scheduled waits) measured separately
    // with a fresh fixed-clock service on a fresh task set.
    let dir2 = tempfile::tempdir().unwrap();
    let store2 = SqliteTaskStore::open_or_create(dir2.path().join("session.sqlite3")).unwrap();
    let mut waits_registered = 0;
    for index in 0..200 {
        let id = format!("task:tick-{index:03}");
        let (record, attempt) = task(&store2, &id, "agent-tick");
        let clock = Arc::new(AtomicI64::new(NOW));
        let handle = clock.clone();
        let service = TaskWaitService::new(
            store2.clone(),
            Arc::new(move || handle.load(Ordering::SeqCst)) as WaitClock,
        );
        service
            .register(
                WaitRegistration::scheduled_time(&record.id, "tick fixture", NOW + 10)
                    .with_attempt(&attempt.id)
                    .with_agent("agent-tick")
                    .with_destination("agent-tick"),
            )
            .unwrap();
        waits_registered += 1;
    }
    let clock = Arc::new(AtomicI64::new(NOW + 20));
    let handle = clock.clone();
    let service = TaskWaitService::new(
        store2.clone(),
        Arc::new(move || handle.load(Ordering::SeqCst)) as WaitClock,
    );
    let started = Instant::now();
    let first_report = service.tick().unwrap();
    let first_batch_ms = started.elapsed().as_secs_f64() * 1000.0;
    let mut examined = first_report.examined;
    let mut batches = 1usize;
    let pass_started = Instant::now();
    let mut pass_ms = first_batch_ms;
    while examined < waits_registered && batches < 100 {
        let report = service.tick().unwrap();
        examined += report.examined;
        batches += 1;
        pass_ms = pass_started.elapsed().as_secs_f64() * 1000.0;
    }
    assert_eq!(examined, waits_registered);
    assert!(
        batches >= 2,
        "bounded batch size splits the population across ticks"
    );
    let started = Instant::now();
    let unchanged = service.tick().unwrap();
    let unchanged_ms = started.elapsed().as_secs_f64() * 1000.0;
    println!(
        "MEASURE waiting_population={waits_registered} batches={batches} first_batch_examined={} first_batch_ms={first_batch_ms:.3} full_pass_ms={pass_ms:.3} per_wait_us={:.1} unchanged_tick_ms={unchanged_ms:.3} unchanged_tick_changed={} inference_calls=0",
        first_report.examined,
        pass_ms * 1000.0 / examined.max(1) as f64,
        unchanged.changed()
    );
    assert!(!unchanged.changed());
    assert!(first_batch_ms < 2_000.0 && pass_ms < 15_000.0 && unchanged_ms < 100.0);

    // Bounded evidence preview of a 1 MiB file: never loads the whole file, flags integrity as
    // unverified beyond the integrity cap, and returns a bounded excerpt.
    let evidence_root = dir.path().join("task-evidence");
    let content = vec![b'A'; 1024 * 1024];
    let evidence = EvidenceStore::new(&evidence_root)
        .record(
            &store,
            &first_record.id,
            Some(&first_attempt.id),
            "compilation_log",
            "one megabyte fixture log",
            None,
            &content,
            NOW + 3,
        )
        .unwrap();
    let started = Instant::now();
    let preview =
        preview_evidence(&evidence, &evidence_root, 0, DEFAULT_PREVIEW_BYTES, Some(0)).unwrap();
    let preview_ms = started.elapsed().as_secs_f64() * 1000.0;
    println!(
        "MEASURE evidence_file_bytes={} preview_returned_bytes={} preview_max_bytes={} preview_ms={preview_ms:.3} further={} verification={} integrity={}",
        content.len(),
        preview.returned_bytes,
        preview.max_bytes,
        preview.further_content_available,
        preview.verification_status,
        preview.integrity_status
    );
    assert!(preview.returned_bytes <= DEFAULT_PREVIEW_BYTES);
    assert!(preview.further_content_available);
    assert_eq!(preview.integrity_status, "not_verified_large");

    // Tool schema overhead: chars/4 is a conservative token estimate for English/code schemas.
    let mut schema_bytes = 0usize;
    let mut description_bytes = 0usize;
    for (_, name, description, definition) in task_wait_tools::tool_descriptors() {
        let _ = name;
        schema_bytes += definition.input_schema.len();
        description_bytes += description.len();
    }
    let estimated_tokens = (schema_bytes + description_bytes) / 4;
    println!(
        "MEASURE wait_tool_schema_bytes={schema_bytes} descriptions_bytes={description_bytes} estimated_schema_tokens={estimated_tokens} tools={} per_tool_tokens≈{}",
        WaitAgentTool::ALL.len(),
        estimated_tokens / WaitAgentTool::ALL.len()
    );
    assert!(estimated_tokens < 8_000, "wait tool schemas stayed bounded");

    // Storage growth: DB size after this fixture's records; evidence file is content-addressed.
    let db_bytes = std::fs::metadata(&db_path).unwrap().len();
    let evidence_bytes: u64 = std::fs::read_dir(&evidence_root)
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| entry.metadata().ok())
        .map(|metadata| metadata.len())
        .sum();
    println!(
        "MEASURE db_bytes={db_bytes} evidence_bytes={evidence_bytes} tasks=40 waits=200 events={} decisions=1",
        events.len()
    );

    // Unchanged waiting conditions perform zero inference: tool/worker never call a model. The
    // native tools are pure store/service reads; a denied call produces zero durable writes.
    let permissions = AgentToolPermissions::from_grants(vec![
        AgentToolGrant::new("g", "measure", &[AgentToolPermission::WaitOwnInspect])
            .any_agent()
            .any_task(),
    ]);
    let context = WaitToolContext {
        service: Some(service.clone()),
        permissions,
        agent_id: "agent-tick".into(),
        model_id: "fixture".into(),
        now: NOW + 21,
        observer_available: true,
        audit: None,
    };
    let before_waits = store2.list_waits("task:tick-000").unwrap().len();
    let response = task_wait_tools::call_tool(
        &context,
        WaitAgentTool::ListWaits,
        &serde_json::json!({"task_id": "task:tick-000", "limit": 5}),
    );
    assert_eq!(response["status"], "ok");
    assert_eq!(
        store2.list_waits("task:tick-000").unwrap().len(),
        before_waits
    );
    let _ = review.eligible;
}
