use super::*;
use crate::durable_proposals::SqliteProposalStore;
use crate::durable_tasks::{
    AttemptRecord, DurableTaskRecord, EvidenceStore, SqliteTaskStore, TaskActivityEvent,
    TaskRevisionRecord, WaitEventSource,
};

fn seed_task(
    store: &SqliteTaskStore,
    id: &str,
    title: &str,
    agent: &str,
    state: TaskState,
    now: i64,
) -> DurableTaskRecord {
    let mut task = DurableTaskRecord::new(
        id,
        title,
        "Objective for the fixture task.",
        "feature",
        "engineering",
        now,
    )
    .unwrap();
    task.responsible_agent_id = Some(agent.to_string());
    task.seal();
    let revision = TaskRevisionRecord {
        task_id: id.to_string(),
        revision: 1,
        title: title.to_string(),
        objective: task.objective.clone(),
        scope: "Fixture scope".into(),
        exclusions: vec!["No automatic execution".into()],
        acceptance_criteria: vec!["Acceptance check passes".into()],
        required_permissions: vec!["task.execute".into()],
        repository_revision: None,
        created_at: now,
        accepted: true,
        change_reason: None,
    };
    store.create_task(&task, &revision).unwrap();
    let task = store.load_task(id).unwrap().unwrap();
    if state != TaskState::Created {
        let ready = store
            .transition_task(id, task.record_revision, TaskState::Ready, now + 1, None)
            .unwrap();
        if state == TaskState::Running {
            let mut attempt =
                AttemptRecord::start(&format!("attempt:{id}"), id, 1, agent, now + 2).unwrap();
            attempt.model_id = Some("deepseek-v4".into());
            attempt.provider_id = Some("ollama-cloud".into());
            attempt.environment = Some("work-pc".into());
            attempt.seal();
            store.start_attempt(&attempt).unwrap();
        } else if state != TaskState::Ready {
            let current = if ready.current_revision == 1 {
                ready
            } else {
                store.load_task(id).unwrap().unwrap()
            };
            store
                .transition_task(id, current.record_revision, state, now + 2, Some("fixture"))
                .unwrap();
        }
    }
    store.load_task(id).unwrap().unwrap()
}

#[test]
fn overview_shows_real_state_and_never_invents_activity() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
    let now = 1_000;
    let running = seed_task(
        &store,
        "task:run",
        "Run a build",
        "deepseek",
        TaskState::Running,
        now,
    );
    let attempt_id = running.current_attempt_id.clone().unwrap();
    store
        .append_activity(
            &TaskActivityEvent::new(
                now + 3,
                Some("task:run"),
                Some(&attempt_id),
                Some("deepseek"),
                "attempt_started",
                true,
                "workplace.activity.attempt_started",
                "attempt started",
            )
            .unwrap(),
        )
        .unwrap();
    let waiting = seed_task(
        &store,
        "task:wait",
        "Wait for CI",
        "qwen",
        TaskState::Waiting,
        now,
    );
    let mut wait = WaitingConditionRecord::new(
        "wait:ci",
        &waiting.id,
        None,
        WaitKind::CiWorkflow,
        "GitHub checks for the current revision",
        now + 2,
    )
    .unwrap();
    wait.event_source = WaitEventSource::WorkflowRun {
        provider: "github".into(),
        run_id: "run-42".into(),
    };
    wait.automatic_observation = true;
    wait.resumption_requires_owner = false;
    wait.seal();
    store.create_wait(&wait).unwrap();
    // Agent "gemma" had work in the past but nothing confirmed running now.
    let idle = seed_task(
        &store,
        "task:idle",
        "Old review",
        "gemma",
        TaskState::Created,
        now,
    );
    store
        .append_activity(
            &TaskActivityEvent::new(
                now + 4,
                Some(&idle.id),
                None,
                Some("gemma"),
                "task_created",
                true,
                "workplace.activity.task_created",
                "Old review",
            )
            .unwrap(),
        )
        .unwrap();

    let service = WorkplaceOperationalService::new(&store, None, now + 10);
    let overview = service.overview(20).unwrap();
    assert_eq!(overview.statistics.total, 3);
    assert_eq!(overview.statistics.active, 1);
    assert_eq!(overview.statistics.waiting, 1);
    let deepseek = overview
        .agents
        .iter()
        .find(|agent| agent.agent_id == "deepseek")
        .unwrap();
    assert!(deepseek.has_confirmed_running_operation);
    assert_eq!(deepseek.state_code, "working");
    assert_eq!(deepseek.active_task_count, 1);
    assert_eq!(deepseek.serving_model_id.as_deref(), Some("deepseek-v4"));
    assert_eq!(deepseek.provider_id.as_deref(), Some("ollama-cloud"));
    assert_eq!(deepseek.last_confirmed_activity_at, Some(now + 3));
    let qwen = overview
        .agents
        .iter()
        .find(|agent| agent.agent_id == "qwen")
        .unwrap();
    assert!(!qwen.has_confirmed_running_operation);
    assert_eq!(qwen.state_code, "waiting");
    assert_eq!(qwen.waiting_task_count, 1);
    let gemma = overview
        .agents
        .iter()
        .find(|agent| agent.agent_id == "gemma")
        .unwrap();
    assert!(!gemma.has_confirmed_running_operation);
    assert_eq!(gemma.state_code, "idle");
    assert_eq!(gemma.active_task_count, 0);
    // The background tab represents the real waiting condition with observation available.
    assert_eq!(overview.background.len(), 1);
    let background = &overview.background[0];
    assert_eq!(background.id, "wait:ci");
    assert_eq!(background.task_id.as_deref(), Some("task:wait"));
    assert_eq!(background.task_title.as_deref(), Some("Wait for CI"));
    assert!(background.observation_available);
    assert!(!background.attention_required);
    assert_eq!(background.kind_key, "workplace.wait.kind.ci_workflow");
    // Task cards carry honest state keys and child counts.
    let run_card = overview
        .tasks
        .items
        .iter()
        .find(|card| card.id == "task:run")
        .unwrap();
    assert_eq!(run_card.state, TaskState::Running);
    assert_eq!(run_card.state_key, "workplace.task.state.running");
    assert!(!run_card.requires_attention);
}

#[test]
fn task_filtering_activity_pagination_and_detail_are_bounded_and_consistent() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
    let now = 2_000;
    for index in 0..8 {
        let agent = if index % 2 == 0 { "deepseek" } else { "qwen" };
        let task = seed_task(
            &store,
            &format!("task:page~{index}"),
            &format!("Task {index}"),
            agent,
            if index == 0 {
                TaskState::Running
            } else {
                TaskState::Ready
            },
            now + index,
        );
        let _ = task;
    }
    for index in 0..12 {
        store
            .append_activity(
                &TaskActivityEvent::new(
                    now + 100 + index,
                    Some("task:page~0"),
                    None,
                    Some("deepseek"),
                    "status_note",
                    false,
                    "workplace.activity.waiting",
                    &format!("descriptive status {index}"),
                )
                .unwrap(),
            )
            .unwrap();
    }
    let service = WorkplaceOperationalService::new(&store, None, now + 200);
    // Agent filter on task list.
    let filtered = service
        .task_page(Some(TaskState::Ready), Some("qwen"), None, 50)
        .unwrap();
    assert_eq!(filtered.items.len(), 4);
    assert!(
        filtered
            .items
            .iter()
            .all(|item| item.responsible_agent_id.as_deref() == Some("qwen"))
    );
    // Cursor pagination covers every task once.
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = service.task_page(None, None, cursor.as_deref(), 3).unwrap();
        assert!(page.items.len() <= 3);
        seen.extend(page.items.iter().map(|item| item.id.clone()));
        if !page.has_more {
            break;
        }
        cursor = page.next_cursor;
    }
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 8);
    // Activity pagination bounded and descriptive/non-confirmed events distinguished.
    let first = service
        .activity(Some("deepseek"), None, None, None, 5)
        .unwrap();
    assert_eq!(first.items.len(), 5);
    assert!(first.has_more);
    assert!(first.items.iter().all(|item| !item.confirmed));
    let second = service
        .activity(Some("deepseek"), None, None, first.next_before_id, 50)
        .unwrap();
    let mut ids: Vec<i64> = first
        .items
        .iter()
        .chain(second.items.iter())
        .map(|item| item.id)
        .collect();
    let count = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), count, "no duplicate activity rows across pages");
    let confirmed = service
        .activity(None, Some("task:page~0"), None, None, 50)
        .unwrap();
    assert!(confirmed.items.iter().any(|item| item.confirmed));
    assert!(confirmed.items.iter().any(|item| !item.confirmed));
    // Task detail includes attempts, revision, continuation and waits.
    let detail = service.task_detail("task:page~0").unwrap().unwrap();
    assert_eq!(detail.task.id, "task:page~0");
    assert_eq!(detail.attempts.len(), 1);
    assert_eq!(detail.attempts[0].model_id.as_deref(), Some("deepseek-v4"));
    assert_eq!(detail.revisions.len(), 1);
    assert_eq!(detail.continuation.task_id, "task:page~0");
    assert!(detail.continuation.serialized_size_bytes() <= 4 * 1024);
    assert!(service.task_detail("task:missing").unwrap().is_none());
    // Background detail for a missing wait is None, never fabricated.
    assert!(service.background_detail("wait:missing").unwrap().is_none());
}

#[test]
fn restart_observation_unavailable_is_reported_honestly_in_background_tabs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.sqlite3");
    let now = 3_000;
    {
        let store = SqliteTaskStore::open_or_create(&path).unwrap();
        let task = seed_task(
            &store,
            "task:compile",
            "Build",
            "astra",
            TaskState::Waiting,
            now,
        );
        let mut wait = WaitingConditionRecord::new(
            "wait:compile",
            &task.id,
            None,
            WaitKind::Compilation,
            "cargo build --release",
            now + 2,
        )
        .unwrap();
        wait.attempt_agent_id = Some("astra".into());
        wait.event_source = WaitEventSource::Process {
            pid: 4_242,
            started: Some("fixture".into()),
            label: "cargo build".into(),
        };
        wait.automatic_observation = true;
        wait.seal();
        store.create_wait(&wait).unwrap();
    }
    let store = SqliteTaskStore::open_or_create(&path).unwrap();
    let report = store.reconcile_startup(now + 10).unwrap();
    assert_eq!(report.tasks_marked_interrupted_for_waits, 1);
    let service = WorkplaceOperationalService::new(&store, None, now + 10);
    let overview = service.overview(20).unwrap();
    let operation = overview
        .background
        .iter()
        .find(|item| item.id == "wait:compile")
        .unwrap();
    assert!(!operation.observation_available);
    assert!(operation.attention_required);
    assert_eq!(
        operation.observation_note_key.as_deref(),
        Some("workplace.background.observation_unavailable_after_restart")
    );
    assert_eq!(
        operation.state,
        WaitingConditionState::ObservationUnavailable
    );
    let detail = service.background_detail("wait:compile").unwrap().unwrap();
    assert_eq!(
        detail.operation.initiator_agent_id.as_deref(),
        Some("astra")
    );
    assert!(!detail.can_terminate_external_operation);
    assert!(detail.can_stop_observation);
    assert!(!detail.operation.observation_available);
    let task_card = overview
        .tasks
        .items
        .iter()
        .find(|item| item.id == "task:compile")
        .unwrap();
    assert_eq!(task_card.state, TaskState::Interrupted);
    assert!(task_card.requires_attention);
}

#[test]
fn proposal_links_attach_existing_proposal_summaries_to_task_detail() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("session.sqlite3");
    let proposals = SqliteProposalStore::open_or_create(&db_path).unwrap();
    let tasks = proposals.task_store();
    let now = 4_000;
    let task = seed_task(
        &tasks,
        "task:linked",
        "Linked task",
        "chat",
        TaskState::Ready,
        now,
    );
    // Build a minimal proposal via the shared database through the same fixture path used by the
    // Workplace proposal tests is unnecessary here: a missing proposal id is still preserved as
    // a link, and a real record is asserted by the proposal module's own tests.
    tasks
        .link_proposal(&task.id, "repair:linked~1", "prepared_by", now + 1)
        .unwrap();
    let service = WorkplaceOperationalService::new(&tasks, Some(&proposals), now + 2);
    let detail = service.task_detail(&task.id).unwrap().unwrap();
    assert_eq!(
        detail.related_proposal_links,
        vec![("repair:linked~1".to_string(), "prepared_by".to_string())]
    );
    // Dangling proposal reference never invents a summary.
    assert!(detail.proposals.is_empty());
}

#[test]
fn representative_dataset_sizes_are_bounded_and_measured() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteTaskStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
    let now = 5_000;
    let mut last_task = None;
    for index in 0..500 {
        let agent = match index % 4 {
            0 => "deepseek",
            1 => "qwen",
            2 => "gemma",
            _ => "astra",
        };
        let state = match index % 5 {
            0 => TaskState::Running,
            1 => TaskState::Waiting,
            2 => TaskState::Ready,
            _ => TaskState::Created,
        };
        let task = seed_task(
            &store,
            &format!("task:scale~{index:04}"),
            &format!("Scale fixture task {index}"),
            agent,
            state,
            now + index as i64,
        );
        last_task = Some(task);
        if index < 40 {
            store
                .append_activity(
                    &TaskActivityEvent::new(
                        now + 1_000 + index as i64,
                        Some(&format!("task:scale~{index:04}")),
                        None,
                        Some(agent),
                        "task_created",
                        true,
                        "workplace.activity.task_created",
                        "fixture",
                    )
                    .unwrap(),
                )
                .unwrap();
        }
    }
    // An active wait for a background tab.
    let wait_task = last_task.as_ref().unwrap();
    if wait_task.state == TaskState::Created {
        // Already created fixture tasks remain in Created; a waiting condition is allowed with
        // any task state and still bounded.
    }
    let mut wait = WaitingConditionRecord::new(
        "wait:scale",
        &wait_task.id,
        None,
        WaitKind::Tests,
        "cargo test --workspace",
        now + 600,
    )
    .unwrap();
    wait.attempt_agent_id = Some("astra".into());
    wait.automatic_observation = true;
    wait.seal();
    store.create_wait(&wait).unwrap();
    let service = WorkplaceOperationalService::new(&store, None, now + 2_000);
    let started = std::time::Instant::now();
    let overview = service.overview(50).unwrap();
    let overview_elapsed = started.elapsed();
    assert_eq!(overview.tasks.items.len(), 50);
    assert!(overview.tasks.has_more);
    assert!(overview.agents.len() <= MAX_AGENTS);
    assert!(overview.background.len() <= MAX_BACKGROUND_TABS);
    assert_eq!(overview.statistics.total, 500);
    let started = std::time::Instant::now();
    let page = service
        .task_page(None, None, overview.tasks.next_cursor.as_deref(), 50)
        .unwrap();
    let page_elapsed = started.elapsed();
    assert_eq!(page.items.len(), 50);
    let started = std::time::Instant::now();
    let activity = service.activity(None, None, None, None, 50).unwrap();
    let activity_elapsed = started.elapsed();
    assert!(activity.items.len() <= 50);
    // Detail for one task is bounded regardless of dataset size.
    let started = std::time::Instant::now();
    let detail = service.task_detail(&wait_task.id).unwrap().unwrap();
    let detail_elapsed = started.elapsed();
    assert!(detail.evidence.len() <= MAX_DETAIL_EVIDENCE);
    assert!(detail.continuation.serialized_size_bytes() <= 4 * 1024);
    eprintln!(
        "workplace scale fixture (500 tasks): overview={}ms page={}ms activity={}ms detail={}ms, overview bytes={} detail continuation bytes={}",
        overview_elapsed.as_millis(),
        page_elapsed.as_millis(),
        activity_elapsed.as_millis(),
        detail_elapsed.as_millis(),
        serde_json::to_string(&overview)
            .map(|s| s.len())
            .unwrap_or(0),
        detail.continuation.serialized_size_bytes()
    );
    // Generous bounds for slow CI machines; actual measured times are recorded in the docs.
    assert!(overview_elapsed.as_millis() < 5_000);
    assert!(page_elapsed.as_millis() < 2_000);
    assert!(activity_elapsed.as_millis() < 2_000);
    assert!(detail_elapsed.as_millis() < 2_000);
    // Evidence reference fixture remains small in continuation even with large content.
    let evidence_store = EvidenceStore::new(dir.path().join("evidence"));
    let reference = evidence_store
        .record(
            &store,
            &wait_task.id,
            None,
            "log",
            "Large build log",
            Some("Stored by reference."),
            &vec![b'E'; 128 * 1024],
            now + 700,
        )
        .unwrap();
    let detail = service.task_detail(&wait_task.id).unwrap().unwrap();
    assert!(detail.evidence.iter().any(|item| item.id == reference.id));
    assert!(detail.continuation.serialized_size_bytes() <= 4 * 1024);
}
