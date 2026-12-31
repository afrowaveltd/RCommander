//! Separate-process owner CLI acceptance test for ORD.3 interventions, impact analysis,
//! adaptation gates, delivery cursors and revision-aware evidence.

use serde_json::Value;
use std::path::Path;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_rcommander")
}

fn run(profile: &Path, args: &[&str]) -> Value {
    let output = Command::new(bin())
        .args(args)
        .env("RCOMMANDER_CONFIG_DIR", profile)
        .output()
        .expect("run rcommander");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let value: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|_| {
        panic!(
            "expected JSON from {:?} (status {:?})\nstdout: {stdout}\nstderr: {stderr}",
            args,
            output.status.code()
        )
    });
    assert!(
        output.status.success(),
        "command {:?} failed: {value}\nstderr: {stderr}",
        args
    );
    value
}

fn run_fail(profile: &Path, args: &[&str]) -> Value {
    let output = Command::new(bin())
        .args(args)
        .env("RCOMMANDER_CONFIG_DIR", profile)
        .output()
        .expect("run rcommander");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        !output.status.success(),
        "command {:?} unexpectedly succeeded: {stdout}",
        args
    );
    serde_json::from_str(stdout.trim()).unwrap_or_else(|_| {
        panic!(
            "expected JSON error from {:?} (stderr {stderr}): {stdout}",
            args
        )
    })
}

#[test]
fn owner_cli_intervention_impact_adaptation_delivery_and_evidence_provenance() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let created = run(
        &profile,
        &[
            "orders",
            "create",
            "--requester",
            "customer.alpha",
            "--title",
            "Build SQLite storage",
            "--description",
            "Storage workspace",
            "--assignment",
            "Implement and verify SQLite storage for the workspace.",
            "--confirm",
            "--json",
        ],
    );
    let order = created["data"]["order"]["id"].as_str().unwrap().to_string();
    run(
        &profile,
        &["orders", "activate", &order, "--confirm", "--json"],
    );

    // Completed verified SQLite storage under r1.
    let storage = run(
        &profile,
        &[
            "orders",
            "task-submit",
            &order,
            "--title",
            "Implement SQLite storage layer",
            "--objective",
            "Create the initial SQLite persistence layer and storage tests.",
            "--confirm",
            "--json",
        ],
    );
    let storage_task = storage["data"]["link"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let storage_rev = storage["data"]["task"]["record_revision"].as_u64().unwrap();
    let evidence = run(
        &profile,
        &[
            "orders",
            "task-evidence",
            &order,
            &storage_task,
            "--kind",
            "test_output",
            "--label",
            "SQLite storage tests",
            "--summary",
            "All SQLite storage tests passed",
            "--location-ref",
            "artifact:evidence/sqlite-tests.txt",
            "--confirm",
            "--json",
        ],
    );
    let evidence_id = evidence["data"]["evidence"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let ready = run(
        &profile,
        &[
            "orders",
            "task-transition",
            &order,
            &storage_task,
            "--state",
            "ready",
            "--expected-revision",
            &storage_rev.to_string(),
            "--confirm",
            "--json",
        ],
    );
    let ready_rev = ready["data"]["task"]["record_revision"].as_u64().unwrap();
    run(
        &profile,
        &[
            "orders",
            "task-write",
            &order,
            &storage_task,
            "storage/sqlite.rs",
            "--content",
            "// SQLite storage backend\n",
            "--expected-revision",
            "0",
            "--summary",
            "SQLite storage",
            "--confirm",
            "--json",
        ],
    );
    let completed = run(
        &profile,
        &[
            "orders",
            "task-complete",
            &order,
            &storage_task,
            "--summary",
            "SQLite storage verified",
            "--verification-code",
            "regression_suite",
            "--evidence-ref",
            &evidence_id,
            "--expected-revision",
            &ready_rev.to_string(),
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(completed["data"]["task"]["state"], "completed");

    // Mailbox work in progress depends on storage; independent documentation work.
    let mailbox = run(
        &profile,
        &[
            "orders",
            "task-submit",
            &order,
            "--title",
            "Implement mailbox interface",
            "--objective",
            "Build mailbox screens and message adapters.",
            "--confirm",
            "--json",
        ],
    );
    let mailbox_task = mailbox["data"]["link"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let mailbox_rev = mailbox["data"]["task"]["record_revision"].as_u64().unwrap();
    let mailbox_ready = run(
        &profile,
        &[
            "orders",
            "task-transition",
            &order,
            &mailbox_task,
            "--state",
            "ready",
            "--expected-revision",
            &mailbox_rev.to_string(),
            "--confirm",
            "--json",
        ],
    );
    let mailbox_rev = mailbox_ready["data"]["task"]["record_revision"]
        .as_u64()
        .unwrap();
    let mailbox_running = run(
        &profile,
        &[
            "orders",
            "task-transition",
            &order,
            &mailbox_task,
            "--state",
            "running",
            "--expected-revision",
            &mailbox_rev.to_string(),
            "--confirm",
            "--json",
        ],
    );
    let mailbox_rev = mailbox_running["data"]["task"]["record_revision"]
        .as_u64()
        .unwrap();
    let docs = run(
        &profile,
        &[
            "orders",
            "task-submit",
            &order,
            "--title",
            "Prepare release checklist",
            "--objective",
            "Draft user documentation checklist.",
            "--confirm",
            "--json",
        ],
    );
    let docs_task = docs["data"]["link"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let docs_rev = docs["data"]["task"]["record_revision"].as_u64().unwrap();
    let docs_ready = run(
        &profile,
        &[
            "orders",
            "task-transition",
            &order,
            &docs_task,
            "--state",
            "ready",
            "--expected-revision",
            &docs_rev.to_string(),
            "--confirm",
            "--json",
        ],
    );
    let docs_rev = docs_ready["data"]["task"]["record_revision"]
        .as_u64()
        .unwrap();
    run(
        &profile,
        &[
            "orders",
            "task-transition",
            &order,
            &docs_task,
            "--state",
            "running",
            "--expected-revision",
            &docs_rev.to_string(),
            "--confirm",
            "--json",
        ],
    );
    run(
        &profile,
        &[
            "orders",
            "task-depend",
            &order,
            &mailbox_task,
            "--depends-on",
            &storage_task,
            "--confirm",
            "--json",
        ],
    );
    run_fail(
        &profile,
        &[
            "orders",
            "task-depend",
            &order,
            &mailbox_task,
            "--depends-on",
            "task:missing",
            "--confirm",
            "--json",
        ],
    );

    let change = run(
        &profile,
        &[
            "orders",
            "request-change",
            &order,
            "--title",
            "Add PostgreSQL alongside SQLite",
            "--description",
            "Support PostgreSQL as an additional storage backend.",
            "--assignment",
            "Implement PostgreSQL support alongside SQLite storage with compatibility checks.",
            "--reason",
            "Requester needs PostgreSQL storage.",
            "--confirm",
            "--json",
        ],
    );
    let change_id = change["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(change["data"]["stage"], "impact_ready");
    let impact = run(
        &profile,
        &["orders", "impact", &order, &change_id, "--json"],
    );
    let report = impact["data"]["content"].as_str().unwrap();
    assert!(report.contains(&storage_task));
    assert!(report.contains(&mailbox_task));
    assert!(report.contains(&docs_task));
    assert!(report.contains("historical evidence preserved: yes"));
    assert!(report.contains("not estimated"));
    // Delivery cursor commands are separate from acknowledgement and idempotent.
    let delivered = run(
        &profile,
        &[
            "orders",
            "deliver-events",
            &order,
            "--after-seq",
            "0",
            "--json",
        ],
    );
    assert!(
        delivered["data"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "change_impact_ready")
    );
    let delivered_seq = delivered["data"]["delivered_seq"].as_i64().unwrap();
    let status = run(&profile, &["orders", "delivery-status", &order, "--json"]);
    assert_eq!(status["data"]["my_delivered_seq"], delivered_seq);
    assert_eq!(status["data"]["my_acknowledged_seq"], 0);
    let marked = run(
        &profile,
        &[
            "orders",
            "mark-delivered",
            &order,
            "--seq",
            &delivered_seq.to_string(),
            "--json",
        ],
    );
    assert_eq!(marked["data"]["delivered_seq"], delivered_seq);
    let show = run(&profile, &["orders", "show", &order, "--json"]);
    let expected_order_revision = show["data"]["order"]["record_revision"].as_u64().unwrap();
    let tasks_after_request = run(&profile, &["orders", "tasks", &order, "--json"]);
    let mailbox_view = tasks_after_request["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["link"]["task_id"] == mailbox_task.as_str())
        .unwrap();
    assert_eq!(mailbox_view["task"]["state"], "blocked");
    let docs_view = tasks_after_request["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["link"]["task_id"] == docs_task.as_str())
        .unwrap();
    assert_eq!(docs_view["task"]["state"], "running");
    // Blocked dependent work cannot be transitioned early.
    let blocked_fail = run_fail(
        &profile,
        &[
            "orders",
            "task-transition",
            &order,
            &mailbox_task,
            "--state",
            "ready",
            "--expected-revision",
            &mailbox_rev.to_string(),
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(
        blocked_fail["error"]["code"],
        "order_task_blocked_pending_adaptation"
    );

    run(
        &profile,
        &[
            "orders",
            "accept-change",
            &order,
            &change_id,
            "--expected-order-revision",
            &expected_order_revision.to_string(),
            "--confirm",
            "--json",
        ],
    );
    // Tests must be updated before implementation.
    let early = run_fail(
        &profile,
        &[
            "orders",
            "adapt-implement",
            &order,
            &change_id,
            "--summary",
            "premature",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(
        early["error"]["code"],
        "order_adaptation_invalid_transition"
    );
    run(
        &profile,
        &[
            "orders",
            "adapt-tests",
            &order,
            &change_id,
            "--summary",
            "Storage backend tests updated for both backends",
            "--test-ref",
            "tests/storage_both",
            "--confirm",
            "--json",
        ],
    );
    run(
        &profile,
        &[
            "orders",
            "adapt-implement",
            &order,
            &change_id,
            "--summary",
            "Storage adapter generalized",
            "--artifact-path",
            "storage/sqlite.rs",
            "--confirm",
            "--json",
        ],
    );
    let failed = run(
        &profile,
        &[
            "orders",
            "adapt-fail",
            &order,
            &change_id,
            "--summary",
            "Simulated migration regression failed",
            "--next-repair",
            "Fix legacy row migration and rerun both suites",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(failed["data"]["adaptation"]["status"], "failed");
    assert_eq!(failed["data"]["stage"], "adapting");
    run(
        &profile,
        &[
            "orders",
            "adapt-tests",
            &order,
            &change_id,
            "--summary",
            "Legacy row regression test added",
            "--test-ref",
            "tests/storage_legacy_rows",
            "--confirm",
            "--json",
        ],
    );
    run(
        &profile,
        &[
            "orders",
            "adapt-implement",
            &order,
            &change_id,
            "--summary",
            "Legacy row migration adapter implemented",
            "--artifact-path",
            "storage/migration.rs",
            "--confirm",
            "--json",
        ],
    );
    run(
        &profile,
        &[
            "orders",
            "adapt-compat",
            &order,
            &change_id,
            "--summary",
            "Compatibility and migration/rollback validated",
            "--verification-ref",
            "migration: documented",
            "--confirm",
            "--json",
        ],
    );
    let verified = run(
        &profile,
        &[
            "orders",
            "adapt-verify",
            &order,
            &change_id,
            "--summary",
            "Revised storage contract verified for both backends (simulated)",
            "--kind",
            "simulated_backend_test",
            "--test-passed",
            "simulated:sqlite: pass",
            "--test-passed",
            "simulated:postgresql: pass",
            "--verification-ref",
            "simulated:both-backends-evidence",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(verified["data"]["adaptation"]["status"], "completed");
    assert_eq!(verified["data"]["stage"], "completed");
    let tasks_after = run(&profile, &["orders", "tasks", &order, "--json"]);
    let mailbox_view = tasks_after["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["link"]["task_id"] == mailbox_task.as_str())
        .unwrap();
    assert_eq!(mailbox_view["task"]["state"], "ready");
    let docs_view = tasks_after["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["link"]["task_id"] == docs_task.as_str())
        .unwrap();
    assert_eq!(docs_view["task"]["state"], "running");
    // Compatibility review records revision-specific reuse explicitly.
    let compat = run(
        &profile,
        &[
            "orders",
            "evidence-compat",
            &order,
            &evidence_id,
            "--compatible",
            "--rationale",
            "SQLite contract preserved and re-verified after adaptation",
            "--target-revision",
            "2",
            "--change-id",
            &change_id,
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(compat["data"]["compatible"], true);
    run(
        &profile,
        &[
            "orders",
            "doc-create",
            &order,
            "impact_analysis",
            "--confirm",
            "--json",
        ],
    );
    run(
        &profile,
        &["orders", "doc-sync", &order, "--confirm", "--json"],
    );
    let status_doc = run(
        &profile,
        &[
            "orders",
            "doc-read",
            &order,
            "implementation_status",
            "--json",
        ],
    );
    let status_text = status_doc["data"]["content"].as_str().unwrap();
    assert!(status_text.contains("Accepted assignment revision:** r2"));
    assert!(status_text.contains(&change_id));
    assert!(status_text.contains("simulated:postgresql: pass"));
    assert!(status_text.contains("compatible for r2"));
    let handoff = run(
        &profile,
        &[
            "orders",
            "doc-read",
            &order,
            "development_handoff",
            "--json",
        ],
    );
    assert!(
        handoff["data"]["content"]
            .as_str()
            .unwrap()
            .contains("verified r2")
    );
    let export = run(&profile, &["orders", "export", &order, "--json"]);
    assert!(
        export["data"]["evidence_provenance"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["evidence_id"] == evidence_id.as_str()
                && r["origin_assignment_revision"] == 1)
    );
    assert!(
        export["data"]["evidence_compatibilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["compatible"] == true)
    );
    assert!(
        export["data"]["task_dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["task_id"] == mailbox_task.as_str())
    );
    assert_eq!(
        export["data"]["artifact_revisions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["origin_task_id"] == storage_task.as_str())
            .count(),
        1
    );
}
