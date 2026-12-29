//! Milestone 2E.2 acceptance tests: durable tasks, attempts, continuation, waiting conditions and
//! the native read-only Workplace model.
//!
//! Temporary profiles only; real on-disk SQLite databases; full model reconstruction; no network,
//! paid provider, model download or owner profile is touched.

use rc_core::agent_tools::{AgentToolGrant, AgentToolPermission};
use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::model_catalog::{Capability, ModelProfile};
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_core::workload::{Journal, Session, StepSpec, Workload};
use rc_runtime::agent_provider_tools::ProviderAgentTool;
use rc_runtime::durable_proposals::ProposalStore;
use rc_runtime::durable_tasks::{
    AttemptRecord, CheckpointReference, DurableTaskRecord, EvidenceStore, ResultReference,
    SqliteTaskStore, TaskActivityEvent, TaskError, TaskQuery, TaskState, TaskStore,
    WaitEventSource, WaitKind, WaitObservation, WaitObservationOutcome, WaitingConditionRecord,
    WaitingConditionState,
};
use rc_runtime::session_store::{
    SESSION_DATABASE_FILE, SESSION_SCHEMA_VERSION, test_only_read_proposal_json,
    test_only_read_schema_version, test_only_strip_version_three,
};
use rc_runtime::workplace_tasks::WorkplaceOperationalService;
use rc_runtime::workplace_view::WorkplaceProposalFilter;
use rcommander::i18n::{Strings, TranslatorStrings};
use rcommander::model::Model;
use rcommander::model::workplace::WorkplaceSelection;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;

fn settings() -> Settings {
    let now = chrono::Local::now().timestamp();
    let mut settings = Settings {
        language: "en".into(),
        ..Settings::default()
    };
    settings.agent.model_catalog.connections = vec![ProviderConnection {
        id: "ollama-broken".into(),
        kind: ProviderKind::Ollama,
        base_url: "not a valid url".into(),
        ..ProviderConnection::default()
    }];
    settings.agent.model_catalog.models = vec![ModelProfile {
        id: "target:broken".into(),
        connection_id: "ollama-broken".into(),
        model_id: "broken".into(),
        enabled: true,
        capabilities: [Capability::Text].into_iter().collect(),
        ..ModelProfile::default()
    }];
    let mut grant = AgentToolGrant::new(
        "test-repair-grant",
        "test repair proposal grant",
        &[AgentToolPermission::ProviderRepairPropose],
    )
    .any_connection()
    .agent("chat");
    grant.expires = Some(now + 7200);
    settings.agent.agent_tool_grants = vec![grant];
    settings
}

fn propose_fix(model: &Model) -> String {
    let response = model.call_provider_agent_tool(
        ProviderAgentTool::ProposeRepair,
        &json!({"connection": "ollama-broken", "kind": "fix_endpoint"}),
    );
    assert_eq!(response["status"], "ok", "{response}");
    response["data"]["proposals"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["kind"] == "fix_endpoint")
                .and_then(|row| row["id"].as_str())
        })
        .unwrap_or_else(|| panic!("prepared proposal missing: {response}"))
        .to_string()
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

fn verified_result(attempt: &AttemptRecord, id: &str, evidence: &[&str]) -> ResultReference {
    ResultReference {
        id: id.to_string(),
        attempt_id: attempt.id.clone(),
        task_revision: attempt.task_revision,
        summary: "tests passed".into(),
        verified: true,
        verification_code: "tests_passed".into(),
        evidence_refs: evidence.iter().map(|item| item.to_string()).collect(),
        created_at: 500,
    }
}

#[test]
fn existing_2e1_database_migrates_to_current_schema_without_losing_proposals() {
    let profile = tempfile::tempdir().unwrap();
    let model = boot(profile.path());
    let db_path = profile.path().join(SESSION_DATABASE_FILE);
    let proposal_id = propose_fix(&model);
    let before = test_only_read_proposal_json(&db_path, &proposal_id)
        .unwrap()
        .expect("proposal row written before downgrade fixture");
    assert_eq!(
        test_only_read_schema_version(&db_path).unwrap(),
        SESSION_SCHEMA_VERSION
    );
    drop(model);
    // Build a faithful 2E.1 schema state (version 2) while keeping the real proposal data.
    test_only_strip_version_three(&db_path).unwrap();
    assert_eq!(test_only_read_schema_version(&db_path).unwrap(), 2);
    // Opening the profile migrates v2 -> current schema without losing the proposal row.
    let migrated = boot(profile.path());
    assert_eq!(
        test_only_read_schema_version(&db_path).unwrap(),
        SESSION_SCHEMA_VERSION
    );
    let after = test_only_read_proposal_json(&db_path, &proposal_id)
        .unwrap()
        .expect("proposal row still present after migration");
    // Reopening runs 2E.1 recovery revalidation, which may legitimately update the recovery
    // state; the identity and sealed proposal payload must be preserved byte-for-byte.
    let before_json: serde_json::Value = serde_json::from_str(&before).unwrap();
    let after_json: serde_json::Value = serde_json::from_str(&after).unwrap();
    assert_eq!(before_json["id"], after_json["id"]);
    assert_eq!(before_json["proposal_json"], after_json["proposal_json"]);
    assert_eq!(before_json["connection_id"], after_json["connection_id"]);
    let store = migrated.durable_proposal_store.clone().unwrap();
    let loaded = store
        .load(&proposal_id)
        .unwrap()
        .expect("proposal survives migration");
    assert_eq!(loaded.id, proposal_id);
    // The new task schema is present and usable after migration.
    let task_store = migrated.durable_task_store.clone().unwrap();
    new_task(
        &task_store,
        "task-after-migration",
        "After migration",
        "chat",
        1_000,
    );
    assert_eq!(task_store.statistics().unwrap().total, 1);
    // Existing 2E.1 read model still lists the migrated proposal.
    let page = migrated
        .workplace_proposals(&WorkplaceProposalFilter {
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert!(page.items.iter().any(|item| item.id == proposal_id));
}

fn model_boot(profile: &Path) -> Model {
    boot(profile)
}

#[test]
fn durable_task_survives_complete_application_reconstruction() {
    let profile = tempfile::tempdir().unwrap();
    let now = chrono::Local::now().timestamp();
    let evidence_ref_id;
    let (task_id, attempt_id) = {
        let model = model_boot(profile.path());
        let store = model.durable_task_store.clone().expect("task store opened");
        let task = new_task(
            &store,
            "task-feature",
            "Implement a feature",
            "deepseek",
            now,
        );
        let ready = store
            .transition_task(
                &task.id,
                task.record_revision,
                TaskState::Ready,
                now + 1,
                None,
            )
            .unwrap();
        let mut attempt = AttemptRecord::start(
            "attempt-feature-1",
            &ready.id,
            ready.current_revision,
            "deepseek",
            now + 2,
        )
        .unwrap();
        attempt.provider_id = Some("ollama-cloud".into());
        attempt.model_id = Some("deepseek-v4".into());
        attempt.environment = Some("windows-workstation".into());
        attempt.seal();
        let (_, attempt) = store.start_attempt(&attempt).unwrap();
        // Checkpoint and evidence references survive restart.
        store
            .record_checkpoint(
                &ready.id,
                &attempt.id,
                &CheckpointReference {
                    id: "checkpoint-1".into(),
                    kind: "source_edit".into(),
                    summary: "Added durable task module".into(),
                    created_at: now + 3,
                },
                now + 3,
            )
            .unwrap();
        let evidence = EvidenceStore::new(profile.path().join("task-evidence"))
            .record(
                &store,
                &ready.id,
                Some(&attempt.id),
                "log",
                "cargo test output",
                Some("compilation and tests passed"),
                b"running 42 tests\nall passed\n",
                now + 4,
            )
            .unwrap();
        evidence_ref_id = evidence.id.clone();
        (ready.id, attempt.id)
    };
    // Complete application reconstruction from the same profile.
    let model = model_boot(profile.path());
    let store = model
        .durable_task_store
        .clone()
        .expect("task store reopened");
    let task = store.load_task(&task_id).unwrap().expect("task survived");
    assert_eq!(task.title, "Implement a feature");
    // Startup reconciliation already classified the interrupted run; attempt history stays.
    assert_eq!(task.state, TaskState::Interrupted);
    assert_eq!(task.current_attempt_id, None);
    let attempts = store.list_attempts(&task_id).unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].model_id.as_deref(), Some("deepseek-v4"));
    assert_eq!(
        attempts[0].environment.as_deref(),
        Some("windows-workstation")
    );
    assert_eq!(store.list_revisions(&task_id).unwrap().len(), 1);
    assert_eq!(store.list_evidence(&task_id, 8).unwrap().len(), 1);
    // Startup reconciliation classified the interrupted run without executing anything.
    let report = model
        .durable_task_reconciliation_report()
        .expect("startup reconciliation ran");
    assert!(report.tasks_interrupted >= 1);
    let attempts_after = store.list_attempts(&task_id).unwrap();
    assert_eq!(
        attempts_after.len(),
        1,
        "reconciliation never starts a replacement attempt"
    );
    assert_eq!(attempts_after[0].id, attempt_id);
    assert!(attempts_after[0].state.is_terminal());
    assert_eq!(
        attempts_after[0].termination_reason.as_deref(),
        Some("application_restarted")
    );
    // Continuation package survives restart, stays compact and carries stable references.
    let continuation = model
        .workplace_continuation(&task_id)
        .expect("continuation available after restart");
    assert_eq!(continuation.task_id, task_id);
    assert_eq!(continuation.latest_revision, 1);
    assert!(
        continuation
            .evidence_refs
            .iter()
            .any(|id| id == &evidence_ref_id),
        "continuation references the recorded evidence id"
    );
    assert!(continuation.last_verified_step.is_some());
    assert!(continuation.serialized_size_bytes() <= 4 * 1024);
    let json = continuation.to_json().unwrap();
    assert!(json.len() <= 4 * 1024);
    assert!(
        !json.contains("running 42 tests"),
        "large evidence stays by reference"
    );
}

#[test]
fn lifecycle_rejects_invalid_transitions_and_revision_invalidates_stale_results() {
    let profile = tempfile::tempdir().unwrap();
    let model = model_boot(profile.path());
    let store = model.durable_task_store.clone().unwrap();
    let now = 1_000;
    let task = new_task(&store, "task-lifecycle", "Lifecycle task", "deepseek", now);
    // Invalid transitions are rejected with a typed error.
    let error = store
        .transition_task(
            &task.id,
            task.record_revision,
            TaskState::Completed,
            now + 1,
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
        .transition_task(
            &task.id,
            task.record_revision,
            TaskState::Ready,
            now + 2,
            None,
        )
        .unwrap();
    let attempt = AttemptRecord::start(
        "attempt-lifecycle-1",
        &ready.id,
        ready.current_revision,
        "deepseek",
        now + 3,
    )
    .unwrap();
    let (_, attempt) = store.start_attempt(&attempt).unwrap();
    let evidence = EvidenceStore::new(profile.path().join("task-evidence"))
        .record(
            &store,
            &ready.id,
            Some(&attempt.id),
            "test",
            "unit tests",
            None,
            b"ok",
            now + 4,
        )
        .unwrap();
    let verified = verified_result(&attempt, "result-1", &[&evidence.id]);
    let with_result = store.record_result(&verified, now + 5).unwrap();
    // Revising the task invalidates the old revision's attempt/result.
    let revised = store
        .revise_task(
            &ready.id,
            with_result.record_revision,
            "Lifecycle task revised",
            "Objective changed after review",
            Some("owner correction"),
            now + 6,
        )
        .unwrap();
    assert_eq!(revised.current_revision, 2);
    // Late result from the obsolete attempt/revision is refused and never promotes.
    let stale = verified_result(&attempt, "result-stale", &[&evidence.id]);
    assert!(store.record_result(&stale, now + 7).is_err());
    let after_stale = store.load_task(&ready.id).unwrap().unwrap();
    assert_eq!(after_stale.current_revision, 2);
    assert!(
        after_stale
            .latest_result
            .as_ref()
            .is_none_or(|result| result.task_revision == 1)
    );
    // A stale attempt cannot complete the revised task either.
    assert!(
        store
            .complete_task(&ready.id, after_stale.record_revision, now + 8, None)
            .is_err()
    );
    let revisions = store.list_revisions(&ready.id).unwrap();
    assert_eq!(revisions.len(), 2);
    assert_eq!(
        revisions[1].change_reason.as_deref(),
        Some("owner correction")
    );
}

#[test]
fn parent_child_relationships_survive_restart_and_reject_cycles() {
    let profile = tempfile::tempdir().unwrap();
    let now = 2_000;
    {
        let model = model_boot(profile.path());
        let store = model.durable_task_store.clone().unwrap();
        let parent = new_task(&store, "task-parent", "Coordinate release", "deepseek", now);
        let mut child = DurableTaskRecord::new(
            "task-child",
            "Review documentation",
            "Review the milestone documentation.",
            "review",
            "documentation",
            now + 1,
        )
        .unwrap();
        child.responsible_agent_id = Some("qwen".into());
        child.seal();
        let revision = child
            .new_revision("Review documentation", &child.objective, now + 1, None)
            .unwrap();
        let parent = store
            .register_child(&parent.id, &child, &revision, "delegated", now + 2)
            .unwrap();
        assert_eq!(parent.state, TaskState::Created);
        // Circular relationship: making the parent a child of its own child fails.
        let grandchild = DurableTaskRecord::new(
            "task-grandchild",
            "Check links",
            "Check the documentation links.",
            "review",
            "documentation",
            now + 3,
        )
        .unwrap();
        let grand_revision = grandchild
            .new_revision("Check links", &grandchild.objective, now + 3, None)
            .unwrap();
        store
            .register_child(
                "task-child",
                &grandchild,
                &grand_revision,
                "delegated",
                now + 4,
            )
            .unwrap();
        // Re-attaching an ancestor under its own descendant would close a cycle and is refused.
        let cycle_child = DurableTaskRecord::new(
            "task-parent",
            "Cycle",
            "Should not attach to its own descendant.",
            "review",
            "documentation",
            now + 5,
        )
        .unwrap();
        let cycle_revision = cycle_child
            .new_revision("Cycle", &cycle_child.objective, now + 5, None)
            .unwrap();
        assert!(
            store
                .register_child(
                    "task-grandchild",
                    &cycle_child,
                    &cycle_revision,
                    "delegated",
                    now + 6,
                )
                .is_err()
        );
        // Deleting a parent with children is refused (no orphaned relationships).
        assert!(store.delete_task("task-child").is_err());
        assert!(store.delete_task(&parent.id).is_err());
        // A child completing its own assignment never completes the parent.
        let child_now = store.load_task("task-child").unwrap().unwrap();
        let child_ready = store
            .transition_task(
                "task-child",
                child_now.record_revision,
                TaskState::Ready,
                now + 7,
                None,
            )
            .unwrap();
        let child_attempt = AttemptRecord::start(
            "attempt-child-1",
            &child_ready.id,
            child_ready.current_revision,
            "qwen",
            now + 8,
        )
        .unwrap();
        let (_, child_attempt) = store.start_attempt(&child_attempt).unwrap();
        let evidence = EvidenceStore::new(profile.path().join("task-evidence"))
            .record(
                &store,
                &child_ready.id,
                Some(&child_attempt.id),
                "document",
                "reviewed document",
                None,
                b"reviewed",
                now + 9,
            )
            .unwrap();
        let result = verified_result(&child_attempt, "result-child", &[&evidence.id]);
        let child_with_result = store.record_result(&result, now + 10).unwrap();
        let completed = store
            .complete_task(
                &child_ready.id,
                child_with_result.record_revision,
                now + 11,
                None,
            )
            .unwrap();
        assert_eq!(completed.state, TaskState::Completed);
        let parent_after = store.load_task("task-parent").unwrap().unwrap();
        assert_eq!(parent_after.state, TaskState::Created);
    }
    let model = model_boot(profile.path());
    let store = model.durable_task_store.clone().unwrap();
    let parent = store.load_task("task-parent").unwrap().unwrap();
    assert_eq!(parent.state, TaskState::Created);
    let children = store.list_children("task-parent").unwrap();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].id, "task-child");
    let detail = model.workplace_task_detail("task-parent").unwrap().unwrap();
    assert_eq!(detail.children.len(), 1);
    assert_eq!(detail.children[0].state, TaskState::Completed);
    assert_eq!(detail.continuation.task_id, "task-parent");
    assert!(
        detail
            .continuation
            .remaining_work
            .iter()
            .any(|item| item.contains("task-child")
                || item.contains("Review")
                || item.contains("children"))
            || !detail.continuation.remaining_work.is_empty()
    );
}

#[test]
fn existing_workload_journal_remains_authoritative_alongside_tasks() {
    let profile = tempfile::tempdir().unwrap();
    let journal = Journal::in_profile(profile.path());
    {
        let mut workload = Workload::new("doc-run", "document one directory", 1);
        let mut session = Session::open(&mut workload, &journal, 1).unwrap();
        session
            .add(StepSpec::new("measure", "measure the directory").accepting("README measured"))
            .unwrap();
    }
    let workload_path = std::fs::read_dir(journal.directory())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .expect("workload journal record written");
    let bytes_before = std::fs::read(&workload_path).unwrap();
    let loaded_before = journal.load("doc-run").unwrap();
    let before_revision = loaded_before.revision;
    {
        let mut model = model_boot(profile.path());
        let store = model.durable_task_store.clone().unwrap();
        let now = 3_000;
        let mut task = DurableTaskRecord::new(
            "task-workload-ref",
            "Track workload integration",
            "Track the existing workload journal by reference.",
            "feature",
            "engineering",
            now,
        )
        .unwrap();
        task.responsible_agent_id = Some("deepseek".into());
        // A task references the workload journal by stable reference; it never owns or copies its
        // execution state.
        task.workspace_ref = Some(format!("workload:{}", loaded_before.id));
        task.seal();
        let revision = task
            .new_revision(
                "Track workload integration",
                &task.objective,
                now,
                Some("initial"),
            )
            .unwrap();
        store.create_task(&task, &revision).unwrap();
        let task = store.load_task("task-workload-ref").unwrap().unwrap();
        store
            .append_activity(
                &TaskActivityEvent::new(
                    now + 1,
                    Some(&task.id),
                    None,
                    Some("deepseek"),
                    "task_created",
                    true,
                    "workplace.activity.task_created",
                    "task references existing workload journal",
                )
                .unwrap(),
            )
            .unwrap();
        model.refresh_workplace();
    }
    let bytes_after = std::fs::read(&workload_path).unwrap();
    assert_eq!(
        bytes_before, bytes_after,
        "task store must not mutate the workload journal"
    );
    let loaded_after = journal.load("doc-run").unwrap();
    assert_eq!(loaded_after.revision, before_revision);
    assert_eq!(loaded_after.objective, "document one directory");
    assert_eq!(loaded_after.steps.len(), 1);
    let model = model_boot(profile.path());
    let detail = model
        .workplace_task_detail("task-workload-ref")
        .unwrap()
        .unwrap();
    assert_eq!(detail.task.id, "task-workload-ref");
    let store = model.durable_task_store.clone().unwrap();
    let task = store.load_task("task-workload-ref").unwrap().unwrap();
    assert_eq!(task.workspace_ref.as_deref(), Some("workload:doc-run"));
}

#[test]
fn large_evidence_is_retrieved_through_references_and_continuation_is_compact() {
    let profile = tempfile::tempdir().unwrap();
    let now = 4_000;
    let (task_id, evidence_id) = {
        let model = model_boot(profile.path());
        let store = model.durable_task_store.clone().unwrap();
        let task = new_task(
            &store,
            "task-evidence",
            "Large build output",
            "deepseek",
            now,
        );
        let ready = store
            .transition_task(
                &task.id,
                task.record_revision,
                TaskState::Ready,
                now + 1,
                None,
            )
            .unwrap();
        let attempt = AttemptRecord::start(
            "attempt-evidence-1",
            &ready.id,
            ready.current_revision,
            "deepseek",
            now + 2,
        )
        .unwrap();
        let (_, attempt) = store.start_attempt(&attempt).unwrap();
        let large = vec![b'X'; 512 * 1024];
        let evidence = EvidenceStore::new(profile.path().join("task-evidence"))
            .record(
                &store,
                &ready.id,
                Some(&attempt.id),
                "log",
                "full compiler output",
                Some("compilation failed with 3 errors"),
                &large,
                now + 3,
            )
            .unwrap();
        assert_eq!(evidence.size_bytes, Some(large.len() as u64));
        assert!(evidence.digest.is_some());
        (ready.id, evidence.id)
    };
    let model = model_boot(profile.path());
    let continuation = model.workplace_continuation(&task_id).unwrap();
    assert!(continuation.evidence_refs.contains(&evidence_id));
    assert!(
        continuation.serialized_size_bytes() <= 4 * 1024,
        "continuation must reference large evidence, got {} bytes",
        continuation.serialized_size_bytes()
    );
    let json = continuation.to_json().unwrap();
    assert!(!json.contains(&"X".repeat(64)));
    // Bounded retrieval: full content available by reference, but only within a byte bound.
    let full = model
        .workplace_evidence_content(&evidence_id, 1024 * 1024)
        .unwrap()
        .unwrap();
    assert_eq!(full.len(), 512 * 1024);
    let refused = model
        .workplace_evidence_content(&evidence_id, 1024)
        .unwrap_err();
    assert_eq!(refused.code(), "evidence_limit_exceeded");
    let detail = model.workplace_task_detail(&task_id).unwrap().unwrap();
    assert_eq!(detail.evidence.len(), 1);
    assert_eq!(detail.evidence[0].label, "full compiler output");
    assert!(detail.continuation.serialized_size_bytes() <= 4 * 1024);
}

#[test]
fn waiting_state_survives_restart_without_execution_and_is_idempotent() {
    let profile = tempfile::tempdir().unwrap();
    let now = 5_000;
    let (owner_task_id, process_task_id, owner_wait_id, process_wait_id) = {
        let model = model_boot(profile.path());
        let store = model.durable_task_store.clone().unwrap();
        let owner_task = new_task(
            &store,
            "task-owner-wait",
            "Wait for owner approval",
            "deepseek",
            now,
        );
        let ready = store
            .transition_task(
                &owner_task.id,
                owner_task.record_revision,
                TaskState::Ready,
                now + 1,
                None,
            )
            .unwrap();
        let attempt = AttemptRecord::start(
            "attempt-owner-1",
            &ready.id,
            ready.current_revision,
            "deepseek",
            now + 2,
        )
        .unwrap();
        let (_, attempt) = store.start_attempt(&attempt).unwrap();
        let mut owner_wait = WaitingConditionRecord::new(
            "wait-owner-1",
            &ready.id,
            Some(&attempt.id),
            WaitKind::OwnerApproval,
            "Owner approves the configuration change",
            now + 3,
        )
        .unwrap();
        owner_wait.attempt_agent_id = Some("deepseek".into());
        owner_wait.resumption_requires_owner = true;
        owner_wait.automatic_observation = false;
        owner_wait.seal();
        store.create_wait(&owner_wait).unwrap();
        // A second task waits on an automatic process observation.
        let process_task = new_task(
            &store,
            "task-process-wait",
            "Wait for compilation",
            "astra",
            now + 1,
        );
        let ready2 = store
            .transition_task(
                &process_task.id,
                process_task.record_revision,
                TaskState::Ready,
                now + 2,
                None,
            )
            .unwrap();
        let attempt2 = AttemptRecord::start(
            "attempt-process-1",
            &ready2.id,
            ready2.current_revision,
            "astra",
            now + 3,
        )
        .unwrap();
        let (_, attempt2) = store.start_attempt(&attempt2).unwrap();
        let mut process_wait = WaitingConditionRecord::new(
            "wait-process-restart",
            &ready2.id,
            Some(&attempt2.id),
            WaitKind::Compilation,
            "cargo test --workspace",
            now + 6,
        )
        .unwrap();
        process_wait.attempt_agent_id = Some("astra".into());
        process_wait.event_source = WaitEventSource::Process {
            pid: std::process::id(),
            started: None,
            label: "cargo test".into(),
        };
        process_wait.automatic_observation = true;
        process_wait.seal();
        store.create_wait(&process_wait).unwrap();
        (
            ready.id,
            ready2.id,
            owner_wait.id,
            "wait-process-restart".to_string(),
        )
    };
    // Restart: waiting states survive without automatic execution; the external process wait is
    // honestly reported as observation-unavailable, never as still running or completed.
    let model = model_boot(profile.path());
    let store = model.durable_task_store.clone().unwrap();
    let report = model.durable_task_reconciliation_report().unwrap().clone();
    assert!(report.waits_observation_unavailable >= 1, "{report:?}");
    let process_wait = store.load_wait(&process_wait_id).unwrap().unwrap();
    assert_eq!(
        process_wait.state,
        WaitingConditionState::ObservationUnavailable
    );
    let process_task = store.load_task(&process_task_id).unwrap().unwrap();
    assert!(matches!(
        process_task.state,
        TaskState::Interrupted | TaskState::Waiting | TaskState::Reconciling
    ));
    let attempts = store.list_attempts(&process_task_id).unwrap();
    assert_eq!(
        attempts.len(),
        1,
        "restart never starts automatic execution"
    );
    let overview = model.workplace_overview().unwrap();
    let operation = overview
        .background
        .iter()
        .find(|operation| operation.id == process_wait_id)
        .expect("background tab survives restart");
    assert!(!operation.observation_available);
    assert!(operation.attention_required);
    assert!(!operation.can_terminate_external_operation);
    assert_eq!(
        operation.observation_note_key.as_deref(),
        Some("workplace.background.observation_unavailable_after_restart")
    );
    // The owner-decision wait survives and still needs owner input; nothing was executed.
    let owner_wait = store.load_wait(&owner_wait_id).unwrap().unwrap();
    assert_eq!(owner_wait.state, WaitingConditionState::Active);
    assert_eq!(store.list_attempts(&owner_task_id).unwrap().len(), 1);
    // An unchanged observation consumes zero inference and no new record revision.
    let unavailable = store
        .observe_wait(
            &owner_wait_id,
            None,
            &WaitObservation::Unavailable {
                detail: "owner input required".into(),
            },
            now + 10,
        )
        .unwrap();
    assert_eq!(
        unavailable.outcome,
        WaitObservationOutcome::ObservationUnavailable
    );
    let stable_revision = store
        .load_wait(&owner_wait_id)
        .unwrap()
        .unwrap()
        .record_revision;
    let unchanged = store
        .observe_wait(
            &owner_wait_id,
            None,
            &WaitObservation::Unavailable {
                detail: "owner input required".into(),
            },
            now + 11,
        )
        .unwrap();
    assert_eq!(unchanged.outcome, WaitObservationOutcome::Unchanged);
    assert_eq!(
        store
            .load_wait(&owner_wait_id)
            .unwrap()
            .unwrap()
            .record_revision,
        stable_revision
    );
    assert_eq!(store.list_attempts(&owner_task_id).unwrap().len(), 1);
    assert_eq!(
        store
            .load_task(&owner_task_id)
            .unwrap()
            .unwrap()
            .latest_result,
        None
    );
    // Duplicate completion notifications remain idempotent.
    let manual_wait = {
        let mut wait = WaitingConditionRecord::new(
            "wait-manual-satisfied",
            &owner_task_id,
            None,
            WaitKind::ScheduledTime,
            "Scheduled nightly run",
            now + 20,
        )
        .unwrap();
        wait.resumption_requires_owner = false;
        wait.automatic_observation = true;
        wait.event_source = WaitEventSource::Time { at: now + 30 };
        wait.seal();
        store.create_wait(&wait).unwrap();
        wait
    };
    let first = store
        .observe_wait(
            &manual_wait.id,
            Some("scheduled-complete"),
            &WaitObservation::Satisfied {
                detail: "scheduled time reached".into(),
            },
            now + 31,
        )
        .unwrap();
    assert_eq!(first.outcome, WaitObservationOutcome::Satisfied);
    let first_result = first.result.clone().expect("satisfaction reports a result");
    let second = store
        .observe_wait(
            &manual_wait.id,
            Some("scheduled-complete"),
            &WaitObservation::Satisfied {
                detail: "duplicate notification".into(),
            },
            now + 32,
        )
        .unwrap();
    assert!(matches!(
        second.outcome,
        WaitObservationOutcome::AlreadySatisfied | WaitObservationOutcome::AlreadyClosed
    ));
    if let Some(duplicate) = &second.result {
        assert_eq!(duplicate.id, first_result.id);
    }
    assert_eq!(
        store.load_wait(&manual_wait.id).unwrap().unwrap().state,
        WaitingConditionState::Satisfied
    );
    // Timeout is not completion: a timed-out wait never creates verified completion evidence.
    let timeout_wait = {
        let mut wait = WaitingConditionRecord::new(
            "wait-timeout",
            &owner_task_id,
            None,
            WaitKind::Tests,
            "CI test completion",
            now + 40,
        )
        .unwrap();
        wait.deadline_at = Some(now + 50);
        wait.automatic_observation = true;
        wait.seal();
        store.create_wait(&wait).unwrap();
        wait
    };
    let timed_out = store
        .observe_wait(&timeout_wait.id, None, &WaitObservation::TimedOut, now + 51)
        .unwrap();
    assert_eq!(timed_out.outcome, WaitObservationOutcome::TimedOut);
    let timed_out_wait = store.load_wait(&timeout_wait.id).unwrap().unwrap();
    assert_eq!(timed_out_wait.state, WaitingConditionState::TimedOut);
    let task_after_timeout = store.load_task(&owner_task_id).unwrap().unwrap();
    assert_ne!(task_after_timeout.state, TaskState::Completed);
    assert_eq!(
        store.load_wait(&owner_wait_id).unwrap().unwrap().state,
        WaitingConditionState::Active
    );
}

#[test]
fn workplace_displays_real_runtime_state_with_selection_filtering_and_pagination() {
    let profile = tempfile::tempdir().unwrap();
    let now = 6_000;
    {
        let model = model_boot(profile.path());
        let store = model.durable_task_store.clone().unwrap();
        // 70 tasks across two agents to exceed one bounded page.
        for index in 0..70 {
            let agent = if index % 2 == 0 { "deepseek" } else { "qwen" };
            let task = new_task(
                &store,
                &format!("task-scale-{index:03}"),
                &format!("Scale task {index}"),
                agent,
                now + index as i64,
            );
            if index == 0 {
                let ready = store
                    .transition_task(
                        &task.id,
                        task.record_revision,
                        TaskState::Ready,
                        now + 100,
                        None,
                    )
                    .unwrap();
                let mut attempt = AttemptRecord::start(
                    "attempt-scale-running",
                    &ready.id,
                    ready.current_revision,
                    "deepseek",
                    now + 101,
                )
                .unwrap();
                attempt.model_id = Some("deepseek-v4".into());
                attempt.provider_id = Some("ollama-cloud".into());
                attempt.seal();
                store.start_attempt(&attempt).unwrap();
            }
            for event in 0..2 {
                store
                    .append_activity(
                        &TaskActivityEvent::new(
                            now + 1_000 + index as i64 * 2 + event,
                            Some(&task.id),
                            None,
                            Some(agent),
                            "status_note",
                            event == 0,
                            "workplace.activity.task_created",
                            &format!("fixture event {index}"),
                        )
                        .unwrap(),
                    )
                    .unwrap();
            }
        }
        let mut wait = WaitingConditionRecord::new(
            "wait-ci-scale",
            "task-scale-000",
            None,
            WaitKind::CiWorkflow,
            "CI checks for the current revision",
            now + 2_000,
        )
        .unwrap();
        wait.attempt_agent_id = Some("qwen".into());
        wait.automatic_observation = true;
        wait.seal();
        store.create_wait(&wait).unwrap();
    }
    let mut model = model_boot(profile.path());
    let store = model.durable_task_store.clone().unwrap();
    // After restart nothing is confirmed running. Start one confirmed attempt and add a manual
    // owner wait so both "working" and "waiting" states come from real current records.
    let live = store
        .transition_task("task-scale-004", 1, TaskState::Ready, now + 5_000, None)
        .unwrap();
    let mut live_attempt = AttemptRecord::start(
        "attempt-scale-live",
        &live.id,
        live.current_revision,
        "deepseek",
        now + 5_001,
    )
    .unwrap();
    live_attempt.model_id = Some("deepseek-v4".into());
    live_attempt.provider_id = Some("ollama-cloud".into());
    live_attempt.seal();
    store.start_attempt(&live_attempt).unwrap();
    let qwen_task = store.load_task("task-scale-001").unwrap().unwrap();
    let mut qwen_wait = WaitingConditionRecord::new(
        "wait-qwen-owner",
        &qwen_task.id,
        None,
        WaitKind::OwnerApproval,
        "Owner answers the review question",
        now + 5_002,
    )
    .unwrap();
    qwen_wait.attempt_agent_id = Some("qwen".into());
    qwen_wait.resumption_requires_owner = true;
    qwen_wait.seal();
    store.create_wait(&qwen_wait).unwrap();
    model.refresh_workplace();
    let state = &model.workplace;
    assert!(state.overview.is_some());
    let overview = state.overview.as_ref().unwrap();
    assert_eq!(overview.statistics.total, 70);
    assert!(state.task_items.len() <= 50, "bounded first task page");
    assert!(state.task_has_more);
    assert_eq!(state.activity.len(), 60, "bounded activity page");
    assert!(state.activity_has_more);
    assert!(overview.agents.len() <= 24);
    let deepseek = overview
        .agents
        .iter()
        .find(|agent| agent.agent_id == "deepseek")
        .unwrap();
    assert!(deepseek.has_confirmed_running_operation);
    assert_eq!(deepseek.state_code, "working");
    let qwen = overview
        .agents
        .iter()
        .find(|agent| agent.agent_id == "qwen")
        .unwrap();
    assert!(!qwen.has_confirmed_running_operation);
    assert_eq!(qwen.state_code, "waiting");
    assert!(overview.background.len() >= 2);
    // Selection, filtering and navigation across entity kinds.
    model.select_workplace_agent("deepseek");
    assert_eq!(
        model.workplace.selection,
        WorkplaceSelection::Agent("deepseek".into())
    );
    assert!(model.workplace.detail_agent.is_some());
    model.toggle_workplace_agent_filter("deepseek");
    assert_eq!(model.workplace.agent_filter.as_deref(), Some("deepseek"));
    assert!(
        model
            .workplace
            .task_items
            .iter()
            .all(|card| card.responsible_agent_id.as_deref() == Some("deepseek"))
    );
    assert!(
        model
            .workplace
            .activity
            .iter()
            .all(|item| item.agent_id.as_deref() == Some("deepseek"))
    );
    let selected_before = model.workplace.selection.clone();
    model
        .durable_task_store
        .as_ref()
        .unwrap()
        .append_activity(
            &TaskActivityEvent::new(
                now + 9_000,
                Some("task-scale-002"),
                None,
                Some("deepseek"),
                "status_note",
                false,
                "workplace.activity.waiting",
                "arrived while browsing",
            )
            .unwrap(),
        )
        .unwrap();
    model.refresh_workplace();
    assert_eq!(model.workplace.selection, selected_before);
    assert!(
        model
            .workplace
            .detail_agent
            .as_ref()
            .unwrap()
            .recent_activity
            .iter()
            .all(|item| item.agent_id.as_deref() == Some("deepseek"))
    );
    model.clear_workplace_agent_filter();
    assert_eq!(model.workplace.agent_filter, None);
    // Pagination: load more tasks appends without duplicates and stays bounded.
    let first_count = model.workplace.task_items.len();
    assert!(first_count <= 50);
    model.load_more_workplace_tasks();
    let after_more = model.workplace.task_items.len();
    assert!(after_more > first_count);
    assert!(after_more <= 200);
    let unique: std::collections::BTreeSet<String> = model
        .workplace
        .task_items
        .iter()
        .map(|card| card.id.clone())
        .collect();
    assert_eq!(unique.len(), after_more, "no duplicate tasks across pages");
    // Older activity appends and stays bounded.
    let activity_before = model.workplace.activity.len();
    model.load_older_workplace_activity();
    assert!(model.workplace.activity.len() > activity_before);
    assert!(model.workplace.activity.len() <= 240);
    // Task detail and continuation.
    model.select_workplace_task("task-scale-000");
    let detail = model.workplace.detail_task.as_ref().unwrap();
    assert_eq!(detail.task.id, "task-scale-000");
    assert!(detail.continuation.serialized_size_bytes() <= 4 * 1024);
    // Background detail inspection.
    model.select_workplace_background("wait-ci-scale");
    let background = model.workplace.detail_background.as_ref().unwrap();
    assert_eq!(background.operation.id, "wait-ci-scale");
    assert_eq!(
        background.operation.task_id.as_deref(),
        Some("task-scale-000")
    );
    assert!(!background.can_terminate_external_operation);
    // A missing entity never fabricates detail; refresh clears stale selection.
    model.select_workplace_task("task-does-not-exist");
    assert!(model.workplace.detail_task.is_none());
    assert_eq!(
        model.workplace.selection,
        WorkplaceSelection::Task("task-does-not-exist".into())
    );
    model.refresh_workplace();
    assert_eq!(model.workplace.selection, WorkplaceSelection::None);
}

#[test]
fn secrets_are_refused_and_never_stored_or_presented() {
    let profile = tempfile::tempdir().unwrap();
    let model = model_boot(profile.path());
    let store = model.durable_task_store.clone().unwrap();
    let now = 7_000;
    let secret = "sk-1234567890abcdef1234567890abcdef";
    // Construction refuses secret-bearing text (token-like assignments and bearer headers).
    let error = DurableTaskRecord::new(
        "task-secret",
        "Configure api_key=sk-1234567890abcdef1234567890abcdef",
        "Use Authorization: Bearer sk-abcdef1234567890abcdef1234567890",
        "repair",
        "configuration",
        now,
    )
    .unwrap_err();
    assert!(matches!(error, TaskError::InvalidInput(_)));
    // A record with secret-bearing text injected after construction is refused on persistence.
    let mut secret_task = DurableTaskRecord::new(
        "task-secret-store",
        "Safe title",
        "Safe objective",
        "repair",
        "configuration",
        now,
    )
    .unwrap();
    secret_task.objective = format!("Use api_key={secret}");
    secret_task.seal();
    let secret_revision = secret_task
        .new_revision("Safe title", "Safe objective", now, None)
        .unwrap();
    assert!(matches!(
        store.create_task(&secret_task, &secret_revision),
        Err(TaskError::InvalidInput(_))
    ));
    // A legitimate task records only safe references and settings keys.
    let task = new_task(&store, "task-safe", "Fix provider endpoint", "chat", now);
    let ready = store
        .transition_task(
            &task.id,
            task.record_revision,
            TaskState::Ready,
            now + 1,
            None,
        )
        .unwrap();
    let attempt = AttemptRecord::start(
        "attempt-safe-1",
        &ready.id,
        ready.current_revision,
        "chat",
        now + 2,
    )
    .unwrap();
    let (_, attempt) = store.start_attempt(&attempt).unwrap();
    store
        .record_checkpoint(
            &ready.id,
            &attempt.id,
            &CheckpointReference {
                id: "checkpoint-safe".into(),
                kind: "settings".into(),
                summary: "Update provider endpoint key only".into(),
                created_at: now + 3,
            },
            now + 3,
        )
        .unwrap();
    let detail = model.workplace_task_detail(&task.id).unwrap().unwrap();
    let json = serde_json::to_string(&detail).unwrap();
    assert!(!json.contains(secret));
    assert!(!json.contains("Authorization:"));
    let db_bytes = std::fs::read(profile.path().join(SESSION_DATABASE_FILE)).unwrap();
    assert!(
        !db_bytes
            .windows(secret.len())
            .any(|window| window == secret.as_bytes())
    );
    // Secret-bearing activity text is refused at the persistence boundary (either when the
    // event is constructed or when it is appended).
    match TaskActivityEvent::new(
        now + 4,
        Some(&task.id),
        None,
        Some("chat"),
        "status_note",
        false,
        "workplace.activity.waiting",
        "api_key=sk-1234567890abcdef1234567890abcdef",
    ) {
        Ok(event) => assert!(store.append_activity(&event).is_err()),
        Err(error) => assert!(matches!(error, TaskError::InvalidInput(_))),
    }
    let overview = model.workplace_overview().unwrap();
    let overview_json = serde_json::to_string(&overview).unwrap();
    assert!(!overview_json.contains(secret));
    assert!(!overview_json.contains("api_key="));
}

#[test]
fn profile_isolation_and_permission_boundaries_hold_for_task_workplace() {
    let profile_a = tempfile::tempdir().unwrap();
    let profile_b = tempfile::tempdir().unwrap();
    let now = 8_000;
    {
        let model = model_boot(profile_a.path());
        let store = model.durable_task_store.clone().unwrap();
        new_task(
            &store,
            "task-profile-a",
            "Only in profile A",
            "deepseek",
            now,
        );
    }
    let model_a = model_boot(profile_a.path());
    assert_eq!(model_a.workplace_overview().unwrap().statistics.total, 1);
    // Profile B has its own database and cannot see profile A's tasks.
    let model_b = model_boot(profile_b.path());
    assert_eq!(model_b.workplace_overview().unwrap().statistics.total, 0);
    // Copying profile A's database into profile B is refused by profile identity; Workplace
    // reports storage unavailability and manual paths stay available.
    let source = profile_a.path().join(SESSION_DATABASE_FILE);
    let target_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(target_dir.path().join("workspace")).unwrap();
    std::fs::copy(&source, target_dir.path().join(SESSION_DATABASE_FILE)).unwrap();
    let mut copied = model_boot(target_dir.path());
    let failure = copied.workplace_overview().unwrap_err();
    assert_eq!(failure.code, "profile_mismatch");
    copied.refresh_workplace();
    assert!(copied.workplace.storage_failure.is_some());
    // Manual file panels remain usable: the model booted and its panels still work.
    assert!(!copied.any_panel_shows_workplace());
    // Cross-profile references are refused: a child record pointing at a record from another
    // profile cannot be registered because the parent is absent in this database.
    let store_b = copied.durable_task_store.clone();
    if let Some(store_b) = store_b {
        // If the store opened (should not for copied DB), it must not see profile A's task.
        let tasks = store_b
            .list_tasks(&TaskQuery {
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert!(tasks.tasks.iter().all(|task| task.id != "task-profile-a"));
    }
}

#[test]
fn workplace_locale_packs_have_matching_keys_in_en_cs_and_ar() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let keys = [
        "workplace.title",
        "workplace.pane.menu",
        "workplace.window.menu",
        "workplace.activity.confirmed",
        "workplace.agent.state.working",
        "workplace.task.state.awaiting_owner",
        "workplace.wait.kind.owner_approval",
        "workplace.detail.continuation",
        "workplace.background.observation_unavailable_after_restart",
        "workplace.owner_action.review_decision",
        "workplace.header.summary",
    ];
    for tree in ["crates/rc-i18n/locales", "locales"] {
        let en = std::fs::read_to_string(root.join(tree).join("en.toml")).unwrap();
        let cs = std::fs::read_to_string(root.join(tree).join("cs.toml")).unwrap();
        let ar = std::fs::read_to_string(root.join(tree).join("ar.toml")).unwrap();
        for key in keys {
            let needle = format!("\"{key}\" = ");
            assert!(en.contains(&needle), "{tree}/en missing {key}");
            assert!(cs.contains(&needle), "{tree}/cs missing {key}");
            assert!(ar.contains(&needle), "{tree}/ar missing {key}");
        }
        // Placeholder parity for formatted messages across languages.
        for line in en.lines() {
            let Some(rest) = line.strip_prefix("\"workplace.") else {
                continue;
            };
            let Some((key, value)) = rest.split_once("\" = ") else {
                continue;
            };
            let placeholders = |text: &str| -> std::collections::BTreeSet<String> {
                let mut found = std::collections::BTreeSet::new();
                let mut rest = text;
                while let Some(start) = rest.find('{') {
                    let tail = &rest[start + 1..];
                    let Some(end) = tail.find('}') else { break };
                    found.insert(tail[..end].to_string());
                    rest = &tail[end + 1..];
                }
                found
            };
            let expected = placeholders(value);
            for (lang, text) in [("cs", &cs), ("ar", &ar)] {
                let needle = format!("\"workplace.{key}\" = ");
                let found_line = text
                    .lines()
                    .find_map(|line| line.strip_prefix(&needle))
                    .unwrap_or_else(|| panic!("{tree}/{lang} missing workplace.{key}"));
                assert_eq!(
                    placeholders(found_line),
                    expected,
                    "{tree}/{lang} placeholder mismatch for workplace.{key}"
                );
            }
        }
    }
    // Arabic is right-to-left in the shipped locale pack.
    let strings = TranslatorStrings::discover(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales"),
        "ar",
    );
    assert_eq!(
        rcommander::i18n::Strings::direction(&strings),
        rcommander::i18n::Direction::Rtl
    );
    assert_ne!(Strings::get(&strings, "workplace.title"), "workplace.title");
}

#[test]
fn complete_multi_task_restart_and_observation_scenario() {
    let profile = tempfile::tempdir().unwrap();
    let now = chrono::Local::now().timestamp();
    let (feature_task, review_task, compile_task, ci_task) = {
        let model = model_boot(profile.path());
        let store = model.durable_task_store.clone().unwrap();
        // 1. DeepSeek is implementing a feature (confirmed running attempt).
        let feature = new_task(
            &store,
            "task-feature-release",
            "Implement the release feature",
            "deepseek",
            now,
        );
        let feature_ready = store
            .transition_task(
                &feature.id,
                feature.record_revision,
                TaskState::Ready,
                now + 1,
                None,
            )
            .unwrap();
        let mut feature_attempt = AttemptRecord::start(
            "attempt-feature-1",
            &feature_ready.id,
            feature_ready.current_revision,
            "deepseek",
            now + 2,
        )
        .unwrap();
        feature_attempt.model_id = Some("deepseek-v4".into());
        feature_attempt.provider_id = Some("ollama-cloud".into());
        feature_attempt.seal();
        let (_, feature_attempt) = store.start_attempt(&feature_attempt).unwrap();
        store
            .record_checkpoint(
                &feature_ready.id,
                &feature_attempt.id,
                &CheckpointReference {
                    id: "checkpoint-feature".into(),
                    kind: "source_edit".into(),
                    summary: "Durable storage compiled; tests pending".into(),
                    created_at: now + 3,
                },
                now + 3,
            )
            .unwrap();
        // 2. Qwen is reviewing documentation (waiting on owner input).
        let review = new_task(
            &store,
            "task-review-docs",
            "Review milestone documentation",
            "qwen",
            now + 1,
        );
        let review_ready = store
            .transition_task(
                &review.id,
                review.record_revision,
                TaskState::Ready,
                now + 2,
                None,
            )
            .unwrap();
        let review_attempt = AttemptRecord::start(
            "attempt-review-1",
            &review_ready.id,
            review_ready.current_revision,
            "qwen",
            now + 3,
        )
        .unwrap();
        let (_, review_attempt) = store.start_attempt(&review_attempt).unwrap();
        let mut review_wait = WaitingConditionRecord::new(
            "wait-review-owner",
            &review_ready.id,
            Some(&review_attempt.id),
            WaitKind::OwnerApproval,
            "Owner approves the documentation outline",
            now + 4,
        )
        .unwrap();
        review_wait.attempt_agent_id = Some("qwen".into());
        review_wait.resumption_requires_owner = true;
        review_wait.seal();
        store.create_wait(&review_wait).unwrap();
        // 3. A compilation is running in the background (process wait).
        let compile = new_task(
            &store,
            "task-compile",
            "Compile release build",
            "astra",
            now + 2,
        );
        let compile_ready = store
            .transition_task(
                &compile.id,
                compile.record_revision,
                TaskState::Ready,
                now + 3,
                None,
            )
            .unwrap();
        let compile_attempt = AttemptRecord::start(
            "attempt-compile-1",
            &compile_ready.id,
            compile_ready.current_revision,
            "astra",
            now + 4,
        )
        .unwrap();
        let (_, compile_attempt) = store.start_attempt(&compile_attempt).unwrap();
        let mut compile_wait = WaitingConditionRecord::new(
            "wait-compile",
            &compile_ready.id,
            Some(&compile_attempt.id),
            WaitKind::Compilation,
            "cargo build --release",
            now + 5,
        )
        .unwrap();
        compile_wait.attempt_agent_id = Some("astra".into());
        compile_wait.event_source = WaitEventSource::Process {
            pid: 999_999,
            started: Some("fixture".into()),
            label: "cargo build --release".into(),
        };
        compile_wait.automatic_observation = true;
        compile_wait.seal();
        store.create_wait(&compile_wait).unwrap();
        // 4. A separate task is waiting for CI (scheduled check in the future).
        let ci = new_task(&store, "task-ci", "Wait for CI workflow", "astra", now + 3);
        let ci_ready = store
            .transition_task(&ci.id, ci.record_revision, TaskState::Ready, now + 4, None)
            .unwrap();
        let ci_attempt = AttemptRecord::start(
            "attempt-ci-1",
            &ci_ready.id,
            ci_ready.current_revision,
            "astra",
            now + 5,
        )
        .unwrap();
        let (_, ci_attempt) = store.start_attempt(&ci_attempt).unwrap();
        let mut ci_wait = WaitingConditionRecord::new(
            "wait-ci",
            &ci_ready.id,
            Some(&ci_attempt.id),
            WaitKind::CiWorkflow,
            "CI workflow on the release branch",
            now + 6,
        )
        .unwrap();
        ci_wait.attempt_agent_id = Some("astra".into());
        ci_wait.event_source = WaitEventSource::WorkflowRun {
            provider: "github".into(),
            run_id: "fixture-run".into(),
        };
        ci_wait.automatic_observation = true;
        ci_wait.seal();
        store.create_wait(&ci_wait).unwrap();
        let _ = model;
        (feature.id, review.id, compile.id, ci.id)
    };
    // The owner closes RCommander; next morning the application starts again.
    let mut model = model_boot(profile.path());
    let store = model.durable_task_store.clone().unwrap();
    let report = model.durable_task_reconciliation_report().unwrap().clone();
    assert!(report.tasks_interrupted >= 2, "{report:?}");
    assert!(report.waits_observation_unavailable >= 2, "{report:?}");
    // No automatic execution of interrupted work: still one attempt per task.
    for task_id in [&feature_task, &review_task, &compile_task, &ci_task] {
        assert_eq!(store.list_attempts(task_id).unwrap().len(), 1, "{task_id}");
    }
    // Workplace shows all four tasks, responsible agents and honest states.
    model.refresh_workplace();
    let overview = model.workplace_overview().unwrap();
    assert_eq!(overview.statistics.total, 4);
    let agents: Vec<&str> = overview
        .agents
        .iter()
        .map(|agent| agent.agent_id.as_str())
        .collect();
    assert!(agents.contains(&"deepseek"));
    assert!(agents.contains(&"qwen"));
    assert!(agents.contains(&"astra"));
    // No agent appears actively working after restart until a confirmed running operation exists.
    assert!(
        overview
            .agents
            .iter()
            .all(|agent| !agent.has_confirmed_running_operation)
    );
    // Background tabs list the observable waits and report lost observation honestly.
    assert!(overview.background.len() >= 3);
    let compile_tab = overview
        .background
        .iter()
        .find(|operation| operation.id == "wait-compile")
        .unwrap();
    assert!(!compile_tab.observation_available);
    assert_eq!(compile_tab.task_id.as_deref(), Some(compile_task.as_str()));
    // Owner inspects a compact continuation package for each task from the Workplace detail.
    for task_id in [&feature_task, &review_task, &compile_task, &ci_task] {
        model.select_workplace_task(task_id);
        let detail = model.workplace.detail_task.as_ref().expect("task detail");
        assert_eq!(detail.task.id, *task_id);
        assert!(detail.continuation.serialized_size_bytes() <= 4 * 1024);
        assert_eq!(detail.continuation.task_id, *task_id);
        assert!(detail.attempts.len() == 1);
        assert!(!detail.continuation.objective.is_empty());
    }
    // Task detail for the feature carries the checkpoint summary; the review task keeps its
    // owner-decision wait visible.
    model.select_workplace_task(&feature_task);
    let feature_detail = model.workplace.detail_task.as_ref().unwrap();
    assert_eq!(
        feature_detail.latest_checkpoint_summary.as_deref(),
        Some("Durable storage compiled; tests pending")
    );
    model.select_workplace_task(&review_task);
    let review_detail = model.workplace.detail_task.as_ref().unwrap();
    assert!(
        review_detail
            .waits
            .iter()
            .any(|wait| wait.kind == WaitKind::OwnerApproval && wait.resumption_requires_owner)
    );
    // Shared activity contains confirmed events, filterable by agent.
    let activity = model
        .workplace_activity_page(Some("deepseek"), None, None, 50)
        .unwrap();
    assert!(activity.items.iter().any(|item| item.confirmed));
    assert!(
        activity
            .items
            .iter()
            .all(|item| item.agent_id.as_deref() == Some("deepseek"))
    );
    // The read model is bounded and serializes without secrets.
    let json = serde_json::to_string(&overview).unwrap();
    assert!(!json.contains("sk-1234"));
    assert!(!json.contains("api_key="));
}

#[test]
fn workplace_service_reads_existing_proposal_summaries_for_navigation() {
    let profile = tempfile::tempdir().unwrap();
    let model = boot(profile.path());
    let proposal_id = propose_fix(&model);
    let store = model.durable_task_store.clone().unwrap();
    let now = 9_000;
    let task = new_task(&store, "task-proposal-link", "Relate proposal", "chat", now);
    model
        .link_task_proposal(&task.id, &proposal_id, "prepared_by")
        .unwrap();
    drop(model);
    // Proposal-to-task relationships survive restart.
    let model = boot(profile.path());
    let detail = model
        .workplace_task_detail("task-proposal-link")
        .unwrap()
        .unwrap();
    assert_eq!(detail.related_proposal_links.len(), 1);
    assert_eq!(detail.related_proposal_links[0].0, proposal_id);
    assert_eq!(detail.proposals.len(), 1);
    assert_eq!(detail.proposals[0].id, proposal_id);
    // Existing 2E.1 read model still serves the same proposal for the owner review surface.
    let proposal_detail = model
        .workplace_proposal_detail(&proposal_id)
        .unwrap()
        .expect("existing 2E.1 read model serves the linked proposal");
    assert_eq!(proposal_detail.item.id, proposal_id);
    let task_store = model.durable_task_store.clone().unwrap();
    let proposal_store = model.durable_proposal_store.clone().unwrap();
    let service =
        WorkplaceOperationalService::new(&task_store, Some(proposal_store.as_ref()), now + 10);
    let overview = service.overview(20).unwrap();
    assert_eq!(overview.tasks.items.len(), 1);
}

/// Child-process helper: opens the profile, starts a running attempt and exits normally without
/// finishing it. The parent then proves restart reconciliation never replays the work.
#[test]
fn separate_process_child_leaves_running_attempt() {
    let Ok(profile) = std::env::var("RC_TASK_CHILD_PROFILE") else {
        return;
    };
    let profile = PathBuf::from(profile);
    let model = boot(&profile);
    let store = model.durable_task_store.clone().unwrap();
    let task = new_task(
        &store,
        "task-child-process",
        "Work interrupted by process exit",
        "deepseek",
        10_000,
    );
    let ready = store
        .transition_task(
            &task.id,
            task.record_revision,
            TaskState::Ready,
            10_001,
            None,
        )
        .unwrap();
    let mut attempt = AttemptRecord::start(
        "attempt-child-process",
        &ready.id,
        ready.current_revision,
        "deepseek",
        10_002,
    )
    .unwrap();
    attempt.model_id = Some("deepseek-v4".into());
    attempt.seal();
    store.start_attempt(&attempt).unwrap();
    store
        .append_activity(
            &TaskActivityEvent::new(
                10_003,
                Some(&ready.id),
                Some(&attempt.id),
                Some("deepseek"),
                "status_note",
                false,
                "workplace.activity.running",
                "child process is about to exit",
            )
            .unwrap(),
        )
        .unwrap();
    std::fs::write(profile.join("child-done"), b"ok").unwrap();
}

#[test]
fn running_attempt_survives_real_child_process_exit_as_interrupted() {
    let profile = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let status = Command::new(exe)
        .arg("--exact")
        .arg("separate_process_child_leaves_running_attempt")
        .arg("--nocapture")
        .env("RC_TASK_CHILD_PROFILE", profile.path())
        .status()
        .unwrap();
    assert!(status.success(), "child process failed: {status:?}");
    assert!(profile.path().join("child-done").is_file());
    // The parent process opens the same profile: the child's running task is durable, its
    // attempt is preserved and classified interrupted without automatic replay.
    let model = boot(profile.path());
    let store = model.durable_task_store.clone().unwrap();
    let task = store.load_task("task-child-process").unwrap().unwrap();
    assert_eq!(task.state, TaskState::Interrupted);
    assert_eq!(task.recovery_state.code(), "reconcile_required");
    let attempts = store.list_attempts("task-child-process").unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].id, "attempt-child-process");
    assert_eq!(
        attempts[0].termination_reason.as_deref(),
        Some("application_restarted")
    );
    assert!(attempts[0].state.is_terminal());
    let report = model.durable_task_reconciliation_report().unwrap();
    assert!(report.tasks_interrupted >= 1);
    let overview = model.workplace_overview().unwrap();
    assert_eq!(overview.statistics.total, 1);
    let card = &overview.tasks.items[0];
    assert!(card.requires_attention);
    assert_eq!(card.state, TaskState::Interrupted);
}

#[test]
fn workplace_external_session_owner_flow_approves_exact_scope_and_revokes() {
    let profile = tempfile::tempdir().unwrap();
    let mut model = boot(profile.path());
    let service = model.external_session_service().unwrap();
    let now = chrono::Local::now().timestamp();
    let response = service
        .request_session(
            rc_runtime::external_sessions::ExternalSessionRequest {
                client: rc_runtime::external_sessions::ExternalClientClaim {
                    client_id: "workplace-fixture".into(),
                    client_instance_id: "workplace-fixture-1".into(),
                    display_name: "Workplace fixture client".into(),
                    transport: "stdio_mcp".into(),
                    logical_agent_id: "hermes.workplace".into(),
                    serving_provider_id: Some("fixture-provider".into()),
                    serving_model_id: Some("fixture-model".into()),
                },
                requested_permissions: vec![
                    AgentToolPermission::ExternalTaskSubmit,
                    AgentToolPermission::ExternalTaskInspect,
                ],
                requested_task_types: vec![
                    rc_runtime::external_sessions::ExternalTaskType::CapabilitySummary,
                ],
                requested_duration_seconds: Some(600),
                project_ref: Some("project-fixture".into()),
                workspace_ref: None,
                requested_task_ids: Vec::new(),
                note: Some("owner review fixture".into()),
            },
            now,
        )
        .unwrap();
    let session_id = response["session_id"].as_str().unwrap().to_string();
    model.refresh_workplace();
    assert_eq!(model.workplace.external_sessions.len(), 1);
    assert!(model.workplace.external_sessions[0].waiting_for_owner);

    model.select_workplace_external_session(&session_id);
    let detail = model.workplace.detail_external.as_ref().unwrap();
    assert_eq!(detail.session.state_code, "awaiting_owner_approval");
    assert_eq!(detail.session.requested_permissions.len(), 2);
    assert_eq!(detail.session.granted_permissions.len(), 0);

    model.approve_workplace_external_session(&session_id);
    assert_eq!(model.workplace.external_notice.as_deref(), Some("approved"));
    let detail = model.workplace.detail_external.as_ref().unwrap();
    assert_eq!(detail.session.state_code, "active");
    assert_eq!(detail.session.granted_permissions.len(), 2);
    assert_eq!(detail.session.granted_task_types.len(), 1);
    assert_eq!(
        detail.session.project_ref.as_deref(),
        Some("project-fixture")
    );
    let approved_at = detail.session.approved_at.expect("approved_at");
    assert!(approved_at >= now);
    assert_eq!(detail.session.expires_at, Some(approved_at + 600));

    model.revoke_workplace_external_session(&session_id);
    assert_eq!(model.workplace.external_notice.as_deref(), Some("revoked"));
    assert_eq!(
        model
            .workplace
            .detail_external
            .as_ref()
            .unwrap()
            .session
            .state_code,
        "revoked"
    );
    assert!(
        model
            .workplace
            .detail_external
            .as_ref()
            .unwrap()
            .session
            .revoked_at
            .is_some()
    );
    // The historical granted scope remains visible for audit, but the session is terminal.
    assert!(
        model
            .workplace
            .detail_external
            .as_ref()
            .unwrap()
            .session
            .state
            .is_terminal()
    );
}

#[test]
fn workplace_series_views_and_owner_actions_are_bounded_and_deterministic() {
    use rc_runtime::agent_consultation::{
        CreateSeriesRequest, RoundLimits, RoundMode, SeriesLimits,
    };
    use rc_runtime::external_sessions::{
        ExternalClientClaim, ExternalSessionCredentials, ExternalSessionRequest, ExternalTaskType,
    };

    let profile = tempfile::tempdir().unwrap();
    let mut model = boot(profile.path());
    let now = chrono::Local::now().timestamp();
    let external = model.external_session_service().unwrap();
    let mut sessions: Vec<ExternalSessionCredentials> = Vec::new();
    for suffix in ["alpha", "beta"] {
        let client_id = format!("ui-series-{suffix}");
        let response = external
            .request_session(
                ExternalSessionRequest {
                    client: ExternalClientClaim {
                        client_id: client_id.clone(),
                        client_instance_id: format!("{client_id}-1"),
                        display_name: format!("UI series {suffix}"),
                        transport: "stdio_mcp".into(),
                        logical_agent_id: format!("colleague.{suffix}"),
                        serving_provider_id: Some("fixture-provider".into()),
                        serving_model_id: Some("fixture-model".into()),
                    },
                    requested_permissions: vec![AgentToolPermission::ExternalConsultationReceive],
                    requested_task_types: ExternalTaskType::ALL.to_vec(),
                    requested_duration_seconds: Some(86_400),
                    project_ref: None,
                    workspace_ref: None,
                    requested_task_ids: Vec::new(),
                    note: Some("workplace series fixture".into()),
                },
                now,
            )
            .unwrap();
        let credentials = ExternalSessionCredentials {
            session_id: response["session_id"].as_str().unwrap().to_string(),
            client_id: client_id.clone(),
            client_instance_id: format!("{client_id}-1"),
            client_secret: response["client_secret"].as_str().unwrap().to_string(),
        };
        external
            .approve_session(&credentials.session_id, "owner", None, now)
            .unwrap();
        sessions.push(credentials);
    }
    let service = model.consultation_service().unwrap();
    let created = service
        .create_series(
            CreateSeriesRequest {
                initiator_agent_id: "owner".into(),
                title: "Workplace series".into(),
                question: "What does the fixture evidence support?".into(),
                participant_session_ids: sessions
                    .iter()
                    .map(|session| session.session_id.clone())
                    .collect(),
                owner_participates: false,
                mode: RoundMode::Independent,
                context_refs: vec!["doc:fixture".into()],
                evidence_refs: Vec::new(),
                deadline_in_seconds: Some(3_600),
                round_limits: RoundLimits::default(),
                limits: SeriesLimits::default(),
                language: Some("en".into()),
                idempotency_key: "ui-series-1".into(),
            },
            now,
        )
        .unwrap();
    let series_id = created["series_id"].as_str().unwrap().to_string();
    let round1 = created["round_id"].as_str().unwrap().to_string();

    model.refresh_workplace();
    assert_eq!(model.workplace.series.len(), 1);
    assert_eq!(model.workplace.series[0].series_id, series_id);
    model.select_workplace_series(&series_id);
    assert_eq!(
        model.workplace.selection,
        WorkplaceSelection::Series(series_id.clone())
    );
    let detail = model.workplace.detail_series.as_ref().unwrap();
    assert_eq!(detail.rounds.len(), 1);
    assert_eq!(detail.summary.state_code, "active");
    assert_eq!(detail.findings.len(), 0);

    // The owner discloses round 1, starts round 2 with a snapshot, discloses it and completes.
    model.disclose_workplace_series_round(&series_id, &round1);
    assert_eq!(model.workplace.series_notice.as_deref(), Some("disclosed"));
    model.workplace.series_next_focus = "Re-examine the contradiction.".into();
    model.start_next_workplace_series_round(&series_id);
    assert_eq!(
        model.workplace.series_notice.as_deref(),
        Some("round_started")
    );
    let detail = model.workplace.detail_series.as_ref().unwrap();
    assert_eq!(detail.rounds.len(), 2);
    assert_eq!(detail.snapshots.len(), 1);
    let round2 = detail.rounds[1].round_id.clone();
    model.disclose_workplace_series_round(&series_id, &round2);
    model.complete_workplace_series(&series_id);
    assert_eq!(model.workplace.series_notice.as_deref(), Some("completed"));
    let detail = model.workplace.detail_series.as_ref().unwrap();
    assert_eq!(detail.summary.state_code, "completed");

    // Invalid transitions are surfaced as codes, never as silent success.
    model.start_next_workplace_series_round(&series_id);
    assert_eq!(
        model.workplace.series_notice.as_deref(),
        Some("series_not_active")
    );
}

#[test]
fn workplace_mailbox_views_compose_and_actions_are_bounded_and_durable() {
    use rc_runtime::mailbox::{
        CreateMailboxRequest, DEFAULT_MAILBOX_CAPACITY_BYTES, MailboxFolder, MailboxOwnerKind,
        MailboxSendRequest,
    };

    let profile = tempfile::tempdir().unwrap();
    let mut model = boot(profile.path());
    let now = chrono::Local::now().timestamp();
    let service = model.mailbox_service().unwrap();
    let owner = service
        .create_mailbox(
            CreateMailboxRequest {
                owner_kind: MailboxOwnerKind::Human,
                owner_id: "owner".into(),
                display_name: "Slávek".into(),
                local_part: None,
                aliases: Vec::new(),
                capacity_bytes: Some(DEFAULT_MAILBOX_CAPACITY_BYTES),
            },
            now,
        )
        .unwrap();
    let alpha = service
        .create_mailbox(
            CreateMailboxRequest {
                owner_kind: MailboxOwnerKind::Agent,
                owner_id: "agent.alpha".into(),
                display_name: "Alpha".into(),
                local_part: None,
                aliases: Vec::new(),
                capacity_bytes: Some(DEFAULT_MAILBOX_CAPACITY_BYTES),
            },
            now,
        )
        .unwrap();
    let sent = service
        .send_message(
            &owner.mailbox_id,
            MailboxSendRequest {
                to: vec!["agent.alpha".into()],
                subject: "Hello, welcome home".into(),
                body: "When you have a free moment, please tell me what kind of projects interest you.".into(),
                idempotency_key: "ui-mailbox-1".into(),
                ..MailboxSendRequest::default()
            },
            now,
        )
        .unwrap();
    let message_id = sent["message_id"].as_str().unwrap().to_string();

    model.refresh_workplace();
    assert_eq!(model.workplace.mailboxes.len(), 2);
    model.select_workplace_mailbox(&alpha.mailbox_id);
    assert_eq!(model.workplace.mailbox_folder, MailboxFolder::Inbox);
    assert_eq!(model.workplace.mailbox_messages.len(), 1);
    assert_eq!(model.workplace.mailbox_total, 1);
    assert_eq!(
        model
            .workplace
            .mailbox_status
            .as_ref()
            .unwrap()
            .unread_count,
        1
    );
    assert!(model.workplace.mailbox_storage.as_ref().unwrap().used_bytes > 0);
    assert_eq!(model.workplace.mailbox_folders.len(), 5);
    model.select_workplace_mailbox_message(&message_id);
    let detail = model.workplace.mailbox_selected_message.as_ref().unwrap();
    assert!(
        detail["body"]
            .as_str()
            .unwrap()
            .contains("kind of projects")
    );
    assert_eq!(detail["content_trust"], "data_only");
    assert_eq!(model.workplace.mailbox_thread.as_ref().unwrap().total, 1);

    model.workplace_mailbox_mark_read(&message_id, true);
    assert_eq!(
        model.workplace.mailbox_notice.as_deref(),
        Some("marked_read")
    );
    assert_eq!(
        model
            .workplace
            .mailbox_status
            .as_ref()
            .unwrap()
            .unread_count,
        0
    );
    model.workplace_mailbox_flag(&message_id, true);
    assert_eq!(
        model.workplace.mailbox_selected_message.as_ref().unwrap()["starred"],
        true
    );

    model.begin_workplace_mailbox_reply(&message_id);
    assert!(model.workplace.mailbox_compose_open);
    assert_eq!(model.workplace.mailbox_compose_to, "owner@tokenhouse.local");
    assert_eq!(
        model.workplace.mailbox_compose_subject,
        "Re: Hello, welcome home"
    );
    model.workplace.mailbox_compose_body = "I like careful history projects.".into();
    model.send_workplace_mailbox_message();
    assert_eq!(model.workplace.mailbox_notice.as_deref(), Some("sent"));
    assert!(!model.workplace.mailbox_compose_open);
    assert_eq!(
        model
            .workplace
            .mailbox_status
            .as_ref()
            .unwrap()
            .total_messages,
        2
    );
    let owner_inbox = service
        .list_messages(
            &owner.mailbox_id,
            rc_runtime::mailbox::MailboxListQuery {
                folder: Some(MailboxFolder::Inbox),
                ..rc_runtime::mailbox::MailboxListQuery::default()
            },
        )
        .unwrap();
    assert_eq!(owner_inbox.total, 1);
    assert_eq!(
        owner_inbox.messages[0]["subject"],
        "Re: Hello, welcome home"
    );

    model.set_workplace_mailbox_folder(MailboxFolder::Sent);
    assert_eq!(model.workplace.mailbox_messages.len(), 1);
    let reply_id = model.workplace.mailbox_messages[0]["message_id"]
        .as_str()
        .unwrap()
        .to_string();
    model.workplace_mailbox_folder_action(&reply_id, "archive");
    assert_eq!(model.workplace.mailbox_notice.as_deref(), Some("archive"));
    assert!(model.workplace.mailbox_selected_message.is_none());
    model.set_workplace_mailbox_folder(MailboxFolder::Archive);
    assert_eq!(model.workplace.mailbox_messages.len(), 1);

    // Compose/save draft/edit/discard through the model, and an honest refused send.
    model.begin_workplace_mailbox_compose();
    model.workplace.mailbox_compose_to = "owner@tokenhouse.local".into();
    model.workplace.mailbox_compose_subject = "Later letter".into();
    model.workplace.mailbox_compose_body = "draft body".into();
    model.save_workplace_mailbox_draft();
    assert_eq!(
        model.workplace.mailbox_notice.as_deref(),
        Some("draft_saved")
    );
    model.set_workplace_mailbox_folder(MailboxFolder::Drafts);
    assert_eq!(model.workplace.mailbox_drafts.len(), 1);
    let draft_id = model.workplace.mailbox_drafts[0]["draft_id"]
        .as_str()
        .unwrap()
        .to_string();
    model.edit_workplace_mailbox_draft(&draft_id);
    assert!(model.workplace.mailbox_compose_open);
    assert_eq!(model.workplace.mailbox_compose_body, "draft body");
    model.cancel_workplace_mailbox_compose();
    assert!(!model.workplace.mailbox_compose_open);
    model.workplace_mailbox_discard_draft(&draft_id);
    assert_eq!(
        model.workplace.mailbox_notice.as_deref(),
        Some("draft_discarded")
    );
    assert_eq!(model.workplace.mailbox_drafts.len(), 0);

    model.begin_workplace_mailbox_compose();
    model.workplace.mailbox_compose_subject = "No recipient".into();
    model.workplace.mailbox_compose_body = "hello".into();
    model.send_workplace_mailbox_message();
    assert_eq!(
        model.workplace.mailbox_notice.as_deref(),
        Some("recipient_required")
    );
    assert!(model.workplace.mailbox_compose_open);
    model.cancel_workplace_mailbox_compose();

    // A fresh model over the same profile sees the durable mailboxes.
    let mut reopened = boot(profile.path());
    reopened.refresh_workplace();
    assert_eq!(reopened.workplace.mailboxes.len(), 2);
    reopened.select_workplace_mailbox(&alpha.mailbox_id);
    reopened.set_workplace_mailbox_folder(MailboxFolder::Archive);
    assert_eq!(reopened.workplace.mailbox_messages.len(), 1);
}
