//! Milestone 2E.4 acceptance H: headless CLI and native tool contract consistency, profile
//! isolation, bounded pagination, stable JSON envelopes and explicit confirmation separation.

use rc_core::agent_tools::{AgentToolGrant, AgentToolPermission, AgentToolPermissions};
use rc_runtime::durable_tasks::{
    AttemptRecord, DurableTaskRecord, SqliteTaskStore, TaskState, TaskStore,
};
use rc_runtime::session_store::SESSION_DATABASE_FILE;
use rc_runtime::task_wait_service::{TaskWaitService, WaitClock, WaitRegistration};
use rc_runtime::task_wait_tools::{self, WaitAgentTool, WaitToolContext};
use serde_json::Value;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

const NOW: i64 = 2_000_000;

struct CliFixture {
    dir: tempfile::TempDir,
}

impl CliFixture {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }
    fn config_dir(&self) -> std::path::PathBuf {
        self.dir.path().to_path_buf()
    }
    fn store(&self) -> SqliteTaskStore {
        SqliteTaskStore::open_or_create(self.config_dir().join(SESSION_DATABASE_FILE)).unwrap()
    }
    fn run(&self, args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_rcommander"))
            .args(args)
            .env("RCOMMANDER_CONFIG_DIR", self.config_dir())
            .env("RCOMMANDER_DATA_DIR", env!("CARGO_MANIFEST_DIR"))
            .output()
            .expect("rcommander binary runs")
    }
    fn json(&self, args: &[&str]) -> (i32, Value) {
        let output = self.run(args);
        let code = output.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let value: Value = serde_json::from_str(&stdout)
            .unwrap_or_else(|error| panic!("invalid JSON ({error}) for {args:?}: {stdout}"));
        (code, value)
    }
}

fn fixture_task(
    store: &SqliteTaskStore,
    id: &str,
) -> (DurableTaskRecord, AttemptRecord, String, String) {
    let mut task = DurableTaskRecord::new(
        id,
        "CLI fixture task",
        "Exercise CLI and native tool contracts.",
        "feature",
        "engineering",
        NOW,
    )
    .unwrap();
    task.responsible_agent_id = Some("agent-cli".into());
    task.seal();
    let revision = task
        .new_revision("CLI fixture task", &task.objective, NOW, Some("initial"))
        .unwrap();
    store.create_task(&task, &revision).unwrap();
    store
        .transition_task(id, task.record_revision, TaskState::Ready, NOW + 1, None)
        .unwrap();
    let mut attempt =
        AttemptRecord::start(&format!("attempt:{id}:1"), id, 1, "agent-cli", NOW + 2).unwrap();
    attempt.seal();
    store.start_attempt(&attempt).unwrap();
    let clock = Arc::new(AtomicI64::new(NOW));
    let handle = clock.clone();
    let service = TaskWaitService::new(
        store.clone(),
        Arc::new(move || handle.load(Ordering::SeqCst)) as WaitClock,
    );
    let wait = service
        .register(
            WaitRegistration::scheduled_time(id, "fixture compile", NOW + 10)
                .with_attempt(&attempt.id)
                .with_agent("agent-cli")
                .with_destination("agent-cli"),
        )
        .unwrap();
    clock.store(NOW + 11, Ordering::SeqCst);
    assert_eq!(service.tick().unwrap().satisfied, 1);
    let event = service.latest_event_for_wait(&wait.id).unwrap().unwrap();
    let task = store.load_task(id).unwrap().unwrap();
    (task, attempt, wait.id, event.id)
}

#[test]
fn cli_read_only_inspection_has_stable_versioned_envelopes_and_matches_native_tools() {
    let fixture = CliFixture::new();
    let store = fixture.store();
    let (task, _attempt, wait_id, event_id) = fixture_task(&store, "task:cli");
    // tasks list
    let (code, list) = fixture.json(&["tasks", "list", "--json"]);
    assert_eq!(code, 0, "{list}");
    assert_eq!(list["schema_version"], 1);
    assert_eq!(list["command"], "tasks.list");
    assert_eq!(list["ok"], true);
    assert_eq!(list["passive"], true);
    assert_eq!(list["data"]["tasks"][0]["id"], task.id);
    assert_eq!(list["data"]["limit"], 20);
    // tasks inspect includes durable sections
    let (code, inspect) = fixture.json(&["tasks", "inspect", &task.id, "--json"]);
    assert_eq!(code, 0);
    assert_eq!(inspect["command"], "tasks.inspect");
    assert_eq!(inspect["data"]["task"]["id"], task.id);
    assert!(!inspect["data"]["attempts"].as_array().unwrap().is_empty());
    assert_eq!(inspect["data"]["waits"].as_array().unwrap().len(), 1);
    assert_eq!(
        inspect["data"]["continuation_events"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(inspect["data"]["continuation"]["schema_version"].is_number());
    // tasks continuation and bounded section pagination
    let (code, continuation) = fixture.json(&["tasks", "continuation", &task.id, "--json"]);
    assert_eq!(code, 0);
    assert_eq!(continuation["command"], "tasks.continuation");
    assert!(continuation["data"]["continuation"]["evidence_coverage"]["complete"].is_boolean());
    let (code, section) = fixture.json(&[
        "tasks",
        "continuation-section",
        &task.id,
        "waits",
        "--limit",
        "1",
        "--json",
    ]);
    assert_eq!(code, 0, "{section}");
    assert_eq!(section["command"], "tasks.continuation-section");
    assert_eq!(section["data"]["section"], "waiting_conditions");
    assert_eq!(section["data"]["returned"], 1);
    assert_eq!(section["data"]["items"][0]["id"], wait_id);
    assert_eq!(section["data"]["has_more"], false);
    let (code, section_bad) =
        fixture.json(&["tasks", "continuation-section", &task.id, "bogus", "--json"]);
    assert_ne!(code, 0);
    assert_eq!(section_bad["ok"], false);
    assert_eq!(section_bad["error"]["code"], "invalid_input");
    // waits list / inspect
    let (code, waits) = fixture.json(&["waits", "list", "--task", &task.id, "--json"]);
    assert_eq!(code, 0);
    assert_eq!(waits["command"], "waits.list");
    assert_eq!(waits["data"]["waits"][0]["id"], wait_id);
    let (code, wait_detail) = fixture.json(&["waits", "inspect", &wait_id, "--json"]);
    assert_eq!(code, 0);
    assert_eq!(wait_detail["command"], "waits.inspect");
    assert_eq!(wait_detail["data"]["wait"]["id"], wait_id);
    assert!(wait_detail["data"]["detail"]["lifecycle"].is_string());
    // events list / inspect
    let (code, events) = fixture.json(&["events", "list", "--task", &task.id, "--json"]);
    assert_eq!(code, 0);
    assert_eq!(events["command"], "events.list");
    assert_eq!(events["data"]["events"][0]["id"], event_id);
    let (code, event_detail) = fixture.json(&["events", "inspect", &event_id, "--json"]);
    assert_eq!(code, 0, "{event_detail}");
    assert_eq!(event_detail["command"], "events.inspect");
    assert_eq!(event_detail["data"]["event"]["id"], event_id);
    assert!(event_detail["data"]["review"]["eligible"].is_boolean());
    // Native tool sees the same durable records with the same stable identifiers and envelope.
    let clock = Arc::new(AtomicI64::new(NOW + 11));
    let handle = clock.clone();
    let service = TaskWaitService::new(
        store.clone(),
        Arc::new(move || handle.load(Ordering::SeqCst)) as WaitClock,
    );
    let permissions = AgentToolPermissions::from_grants(vec![
        AgentToolGrant::new("g", "cli parity", &AgentToolPermission::ALL)
            .agent("agent-cli")
            .any_task(),
    ]);
    let context = WaitToolContext {
        service: Some(service),
        permissions,
        agent_id: "agent-cli".into(),
        model_id: "fixture".into(),
        now: NOW + 11,
        observer_available: true,
        audit: None,
    };
    let tool_events = task_wait_tools::call_tool(
        &context,
        WaitAgentTool::ListContinuationEvents,
        &serde_json::json!({"task_id": task.id}),
    );
    assert_eq!(tool_events["status"], "ok", "{tool_events}");
    assert_eq!(tool_events["tool"], "list_continuation_events");
    assert_eq!(tool_events["content_trust"], "data_only");
    assert_eq!(tool_events["data"]["events"][0]["event_id"], event_id);
    assert_eq!(
        tool_events["data"]["events"][0]["delivery_state"],
        events["data"]["events"][0]["delivery_state"]
    );
    let tool_waits = task_wait_tools::call_tool(
        &context,
        WaitAgentTool::ListWaits,
        &serde_json::json!({"task_id": task.id}),
    );
    assert_eq!(tool_waits["status"], "ok", "{tool_waits}");
    assert_eq!(tool_waits["data"]["waits"][0]["wait_id"], wait_id);
    assert_eq!(
        waits["data"]["waits"][0]["state"],
        tool_waits["data"]["waits"][0]["state"]
    );
}

#[test]
fn cli_mutations_require_confirmation_and_profile_isolation_holds() {
    let fixture = CliFixture::new();
    let store = fixture.store();
    let (task, _attempt, wait_id, event_id) = fixture_task(&store, "task:cli-mutate");
    // Without --confirm, nothing changes.
    let output = fixture.run(&["events", "acknowledge", &event_id, "--json"]);
    assert_ne!(output.status.code(), Some(0));
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["ok"], false);
    assert_eq!(response["error"]["code"], "confirmation_required");
    assert_eq!(
        store
            .load_continuation_event(&event_id)
            .unwrap()
            .unwrap()
            .delivery_state
            .code(),
        "pending"
    );
    output_error_code(
        &fixture,
        &["waits", "stop-observation", &wait_id, "--json"],
        "confirmation_required",
    );
    // CLI wait registration reports honestly that no observer remains after exit.
    let (code, registered) = fixture.json(&[
        "waits",
        "register",
        "--task",
        &task.id,
        "--kind",
        "scheduled_time",
        "--after-seconds",
        "120",
        "--awaited",
        "cli scheduled check",
        "--confirm",
        "--json",
    ]);
    assert_eq!(code, 0, "{registered}");
    assert_eq!(registered["command"], "waits.register");
    assert_eq!(registered["passive"], false);
    assert_eq!(registered["data"]["registration"]["status"], "accepted");
    assert_eq!(
        registered["data"]["registration"]["observation_active"],
        false
    );
    assert_eq!(
        registered["data"]["registration"]["observer_after_exit"],
        "none"
    );
    assert_eq!(
        registered["data"]["registration"]["automatic_model_resume"],
        false
    );
    assert_eq!(
        registered["data"]["registration"]["model_polling_required"],
        false
    );
    let new_wait_id = registered["data"]["wait"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    // Stop observation requires confirmation and never claims external termination.
    let (code, stopped) = fixture.json(&[
        "waits",
        "stop-observation",
        &new_wait_id,
        "--confirm",
        "--json",
    ]);
    assert_eq!(code, 0, "{stopped}");
    assert_eq!(stopped["data"]["observation_stopped"], true);
    assert_eq!(stopped["data"]["external_process_terminated"], false);
    assert!(
        !store
            .load_wait(&new_wait_id)
            .unwrap()
            .unwrap()
            .automatic_observation
    );
    // Acknowledgement is independent of execution approval.
    let (code, acked) = fixture.json(&["events", "acknowledge", &event_id, "--confirm", "--json"]);
    assert_eq!(code, 0, "{acked}");
    assert_eq!(acked["data"]["acknowledgement_only"], true);
    assert_eq!(acked["data"]["continuation_authorized"], false);
    assert_eq!(
        store
            .load_continuation_event(&event_id)
            .unwrap()
            .unwrap()
            .delivery_state
            .code(),
        "acknowledged"
    );
    assert!(store.list_attempts(&task.id).unwrap().len() == 1);
    // Cancel/dismiss preserves evidence and leaves observation untouched.
    let (code, cancelled) = fixture.json(&["events", "cancel", &event_id, "--confirm", "--json"]);
    assert_eq!(code, 0, "{cancelled}");
    assert_eq!(cancelled["data"]["evidence_preserved"], true);
    assert_eq!(cancelled["data"]["observation_unchanged"], true);
    assert!(store.load_continuation_event(&event_id).unwrap().is_some());
    // Profile isolation: another config dir sees neither task nor events.
    let other = CliFixture::new();
    let (code, other_list) = other.json(&["tasks", "list", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(other_list["data"]["tasks"].as_array().unwrap().len(), 0);
    let output = other.run(&["events", "inspect", &event_id, "--json"]);
    assert_ne!(output.status.code(), Some(0));
}

fn output_error_code(fixture: &CliFixture, args: &[&str], expected: &str) {
    let output = fixture.run(args);
    assert_ne!(output.status.code(), Some(0));
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["error"]["code"], expected, "{response}");
}
