//! Separate-process owner CLI acceptance test for ORD.1 shared Order workspace.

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
fn owner_cli_order_scenario_is_scoped_persistent_and_never_exposes_residential_memory() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    // Seed private residence memory through the same CLI profile.
    let resident = run(
        &profile,
        &[
            "residence",
            "create",
            "--owner-kind",
            "agent",
            "--owner-id",
            "agent.private",
            "--display-name",
            "Private Resident",
            "--confirm",
            "--json",
        ],
    )["data"]["resident_id"]
        .as_str()
        .unwrap()
        .to_string();
    run(
        &profile,
        &[
            "memory",
            "--resident",
            &resident,
            "create",
            "--kind",
            "memory",
            "--nature",
            "observation",
            "--title",
            "Private diary",
            "--body",
            "PRIVATE_CLI_RESIDENT_DIARY",
            "--confirm",
            "--json",
        ],
    );
    // Mutations require explicit confirmation.
    let denied = run_fail(
        &profile,
        &[
            "orders",
            "create",
            "--title",
            "No confirm",
            "--assignment",
            "No confirm",
            "--json",
        ],
    );
    assert_eq!(denied["error"]["code"], "usage");
    let a = run(
        &profile,
        &[
            "orders",
            "create",
            "--requester",
            "customer.alpha",
            "--title",
            "Alpha CLI order",
            "--description",
            "Alpha private description",
            "--assignment",
            "Write the alpha draft",
            "--acceptance",
            "Visible evidence",
            "--confirm",
            "--json",
        ],
    );
    let a_id = a["data"]["order"]["id"].as_str().unwrap().to_string();
    assert!(a_id.starts_with("ord:"));
    let b = run(
        &profile,
        &[
            "orders",
            "create",
            "--requester",
            "customer.beta",
            "--title",
            "Beta CLI order",
            "--assignment",
            "Write the beta draft",
            "--confirm",
            "--json",
        ],
    );
    let b_id = b["data"]["order"]["id"].as_str().unwrap().to_string();
    for order_id in [&a_id, &b_id] {
        run(
            &profile,
            &["orders", "activate", order_id, "--confirm", "--json"],
        );
    }
    for (order_id, worker) in [
        (&a_id, "agent.worker"),
        (&a_id, "agent.replacement"),
        (&b_id, "agent.worker"),
    ] {
        run(
            &profile,
            &[
                "orders",
                "invite",
                order_id,
                "--principal",
                worker,
                "--role",
                "worker",
                "--confirm",
                "--json",
            ],
        );
    }
    // Draft + line comment + stale revision conflict without lost changes.
    let first = run(
        &profile,
        &[
            "orders",
            "write",
            &a_id,
            "src/draft.md",
            "--content",
            "line one\nline two\n",
            "--expected-revision",
            "0",
            "--summary",
            "initial draft",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(first["data"]["artifact"]["current_revision"], 1);
    let read = run(
        &profile,
        &["orders", "read", &a_id, "src/draft.md", "--json"],
    );
    assert_eq!(read["data"]["content"], "line one\nline two\n");
    let comment = run(
        &profile,
        &[
            "orders",
            "comment",
            &a_id,
            "--path",
            "src/draft.md",
            "--line",
            "2",
            "--column",
            "1",
            "--body",
            "Please refine this line",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(comment["data"]["location_status"], "current");
    let updated = run(
        &profile,
        &[
            "orders",
            "write",
            &a_id,
            "src/draft.md",
            "--content",
            "line one\nrefined line\n",
            "--expected-revision",
            "1",
            "--summary",
            "worker update",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(updated["data"]["artifact"]["current_revision"], 2);
    let conflict = run_fail(
        &profile,
        &[
            "orders",
            "write",
            &a_id,
            "src/draft.md",
            "--content",
            "must not land",
            "--expected-revision",
            "1",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(conflict["error"]["code"], "order_artifact_conflict");
    let current = run(
        &profile,
        &["orders", "read", &a_id, "src/draft.md", "--json"],
    );
    assert_eq!(current["data"]["content"], "line one\nrefined line\n");
    let comments = run(&profile, &["orders", "comments", &a_id, "--json"]);
    assert_eq!(comments["data"][0]["stale"], true);
    assert_eq!(comments["data"][0]["comment"]["author_id"], "owner");
    let diff = run(
        &profile,
        &[
            "orders",
            "diff",
            &a_id,
            "src/draft.md",
            "--from",
            "1",
            "--to",
            "2",
            "--json",
        ],
    );
    assert_eq!(diff["data"]["added_lines"], 1);
    assert_eq!(diff["data"]["removed_lines"], 1);
    // Failed experiment, evidence, technical failure distinct from cancellation/outcome.
    let task = run(
        &profile,
        &[
            "orders",
            "task-submit",
            &a_id,
            "--title",
            "Translation test",
            "--objective",
            "Try the script and record test evidence.",
            "--confirm",
            "--json",
        ],
    );
    let task_id = task["data"]["task"]["id"].as_str().unwrap().to_string();
    let task_rev = task["data"]["task"]["record_revision"]
        .as_u64()
        .unwrap()
        .to_string();
    let ready = run(
        &profile,
        &[
            "orders",
            "task-transition",
            &a_id,
            &task_id,
            "--state",
            "ready",
            "--expected-revision",
            &task_rev,
            "--confirm",
            "--json",
        ],
    );
    let ready_rev = ready["data"]["task"]["record_revision"]
        .as_u64()
        .unwrap()
        .to_string();
    let running = run(
        &profile,
        &[
            "orders",
            "task-transition",
            &a_id,
            &task_id,
            "--state",
            "running",
            "--expected-revision",
            &ready_rev,
            "--confirm",
            "--json",
        ],
    );
    let run_rev = running["data"]["task"]["record_revision"]
        .as_u64()
        .unwrap()
        .to_string();
    let failed = run(
        &profile,
        &[
            "orders",
            "task-transition",
            &a_id,
            &task_id,
            "--state",
            "failed",
            "--expected-revision",
            &run_rev,
            "--note",
            "table parse failure",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(failed["data"]["task"]["state"], "failed");
    let evidence = run(
        &profile,
        &[
            "orders",
            "task-evidence",
            &a_id,
            &task_id,
            "--kind",
            "test_output",
            "--label",
            "Failed experiment",
            "--summary",
            "table parse failure",
            "--location",
            "artifact:evidence/test-output.txt",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(evidence["data"]["evidence"]["kind"], "test_output");
    let failure = run(
        &profile,
        &[
            "orders",
            "technical-failure",
            &a_id,
            "--summary",
            "tool crashed",
            "--task-id",
            &task_id,
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(failure["data"]["order"]["state"], "active");
    assert!(failure["data"]["order"]["outcome"].is_null());
    // Checkpoint + handoff + removal; shared drawer survives.
    let checkpoint = run(
        &profile,
        &[
            "orders",
            "checkpoint",
            &a_id,
            "--note",
            "Before shift change",
            "--next-step",
            "Resume draft",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(checkpoint["data"]["kind"], "checkpoint");
    let handoff = run(
        &profile,
        &[
            "orders",
            "handoff",
            &a_id,
            "--to",
            "agent.replacement",
            "--note",
            "Shift ended",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(handoff["data"]["kind"], "handoff");
    let removed = run(
        &profile,
        &[
            "orders",
            "remove",
            &a_id,
            "--principal",
            "agent.worker",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(
        removed["data"]["order"]["assigned_worker_id"],
        "agent.replacement"
    );
    let after = run(&profile, &["orders", "show", &a_id, "--json"]);
    assert_eq!(after["data"]["order"]["title"], "Alpha CLI order");
    assert_eq!(after["data"]["artifacts"][0]["current_revision"], 2);
    assert_eq!(
        after["data"]["participants"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["state"] == "active")
            .count(),
        2
    );
    // Shared drawer is separate from residence storage and the profile directory.
    let hex = a_id.strip_prefix("ord:").unwrap();
    let drawer_file = profile
        .join("orders")
        .join(format!("ord_{hex}"))
        .join("drawer")
        .join("src")
        .join("draft.md");
    assert!(
        drawer_file.exists(),
        "expected shared drawer file at {drawer_file:?}"
    );
    assert!(
        !profile
            .join("residences")
            .join(&resident)
            .join("src")
            .join("draft.md")
            .exists()
    );
    // Bounded event replay.
    let events = run(
        &profile,
        &["orders", "events", &a_id, "--limit", "2", "--json"],
    );
    assert_eq!(events["data"]["events"].as_array().unwrap().len(), 2);
    assert_eq!(events["data"]["has_more"], true);
    let cursor = events["data"]["next_cursor"].as_i64().unwrap().to_string();
    let ack = run(&profile, &["orders", "ack", &a_id, &cursor, "--json"]);
    assert_eq!(
        ack["data"]["acknowledged_seq"].as_i64().unwrap(),
        cursor.parse::<i64>().unwrap()
    );
    // Export is scoped to alpha's order only and excludes private resident memory.
    let export = run(&profile, &["orders", "export", &a_id, "--json"]);
    let export_text = export.to_string();
    assert!(export_text.contains("Alpha CLI order"));
    assert!(export_text.contains("src/draft.md"));
    assert!(!export_text.contains("PRIVATE_CLI_RESIDENT_DIARY"));
    assert!(!export_text.contains("Private Resident"));
    assert!(!export_text.contains("Beta CLI order"));
    // Beta's order can be cancelled with a reason while its workspace and events remain inspectable.
    let cancelled = run(
        &profile,
        &[
            "orders",
            "cancel",
            &b_id,
            "--reason",
            "Requester withdrew",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(cancelled["data"]["order"]["state"], "cancelled");
    let beta_show = run(&profile, &["orders", "show", &b_id, "--json"]);
    assert_eq!(
        beta_show["data"]["order"]["cancellation_reason"],
        "Requester withdrew"
    );
    // Complete alpha with a business outcome; cancelled order has no outcome.
    let completed = run(
        &profile,
        &[
            "orders",
            "complete",
            &a_id,
            "--outcome",
            "delivered",
            "--outcome-note",
            "Accepted",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(completed["data"]["order"]["state"], "completed");
    assert_eq!(completed["data"]["order"]["outcome"], "delivered");
    assert!(!completed["data"]["order"]["technical_failure"].is_null());
    let show_beta = run(&profile, &["orders", "show", &b_id, "--json"]);
    assert!(show_beta["data"]["order"]["outcome"].is_null());
    // Listing and restart persistence across separate CLI processes.
    let list = run(&profile, &["orders", "list", "--json"]);
    assert_eq!(list["data"].as_array().unwrap().len(), 2);
    // Changing the request after terminal completion is refused without corrupting the order.
    let refused = run_fail(&profile, &["orders", "pause", &a_id, "--confirm", "--json"]);
    assert_eq!(refused["error"]["code"], "order_invalid_transition");
}
