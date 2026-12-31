//! Separate-process owner CLI acceptance test for ORD.2 standard Order documents, templates,
//! structured issues, conflict reconciliation, handover and export.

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

fn tamper(content: &str, block_id: &str, new_inner: &str) -> String {
    let begin = format!("<!-- rcommander:managed:begin block=\"{block_id}\" -->");
    let start = content.find(&begin).expect("begin marker");
    let inner_start = start + begin.len() + 1;
    let end_marker = "<!-- rcommander:managed:end -->";
    let end_rel = content[inner_start..].find(end_marker).expect("end marker");
    let end = inner_start + end_rel;
    format!(
        "{}{}\n{}\n{}",
        &content[..start],
        begin,
        new_inner.trim_end_matches('\n'),
        &content[end..]
    )
}

#[test]
fn owner_cli_order_documents_initialize_sync_conflict_recover_handover_and_export() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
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
    let created = run(
        &profile,
        &[
            "orders",
            "create",
            "--requester",
            "customer.alpha",
            "--title",
            "Překlad příručky — ترجمة الدليل",
            "--description",
            "Czech and Arabic translation with glossary.",
            "--assignment",
            "Translate the handbook into Czech and Arabic; keep terminology consistent.",
            "--acceptance",
            "Terminology reviewed",
            "--confirm",
            "--json",
        ],
    );
    let order_id = created["data"]["order"]["id"].as_str().unwrap().to_string();
    let docs = run(&profile, &["orders", "docs", &order_id, "--json"]);
    let list = docs["data"].as_array().unwrap();
    assert_eq!(list.len(), 10);
    let assignment = list
        .iter()
        .find(|doc| doc["doc_key"] == "assignment")
        .unwrap();
    assert_eq!(assignment["availability"], "available");
    assert_eq!(assignment["template_variant"], "translation");
    assert_eq!(assignment["template_version"], 1);
    assert_eq!(
        list.iter()
            .find(|doc| doc["doc_key"] == "test_plan")
            .unwrap()["availability"],
        "not_created"
    );
    assert_eq!(
        list.iter().find(|doc| doc["doc_key"] == "readme").unwrap()["availability"],
        "not_created"
    );
    run(
        &profile,
        &["orders", "activate", &order_id, "--confirm", "--json"],
    );
    let section = run(
        &profile,
        &[
            "orders",
            "doc-read",
            &order_id,
            "assignment",
            "--section",
            "assignment",
            "--json",
        ],
    );
    assert!(
        section["data"]["content"]
            .as_str()
            .unwrap()
            .contains("Překlad příručky")
    );
    let read = run(
        &profile,
        &["orders", "doc-read", &order_id, "assignment", "--json"],
    );
    let content = read["data"]["content"].as_str().unwrap().to_string();
    let revision = read["data"]["summary"]["artifact_revision"]
        .as_u64()
        .unwrap();
    assert!(content.contains("block=\"assignment\""));
    let plan = run(
        &profile,
        &[
            "orders",
            "doc-read",
            &order_id,
            "implementation_plan",
            "--json",
        ],
    );
    assert!(
        plan["data"]["content"]
            .as_str()
            .unwrap()
            .contains("Glossary and terminology")
    );
    let edited = format!("{content}\n## Poznámky\n\nČeský text — العربية — 😀\n");
    let edited_path = root.path().join("assignment_edited.md");
    std::fs::write(&edited_path, &edited).unwrap();
    let stale = run_fail(
        &profile,
        &[
            "orders",
            "doc-write",
            &order_id,
            "assignment",
            "--content-file",
            edited_path.to_str().unwrap(),
            "--expected-revision",
            &(revision + 10).to_string(),
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(stale["error"]["code"], "order_artifact_conflict");
    let written = run(
        &profile,
        &[
            "orders",
            "doc-write",
            &order_id,
            "assignment",
            "--content-file",
            edited_path.to_str().unwrap(),
            "--expected-revision",
            &revision.to_string(),
            "--summary",
            "unicode notes",
            "--confirm",
            "--json",
        ],
    );
    assert!(
        written["data"]["content"]
            .as_str()
            .unwrap()
            .contains("العربية")
    );
    let new_rev = written["data"]["summary"]["artifact_revision"]
        .as_u64()
        .unwrap();
    // Structured question and blocker, answer/resolve, and generated Issues.md.
    let question = run(
        &profile,
        &[
            "orders",
            "issue-add",
            &order_id,
            "--kind",
            "question",
            "--title",
            "Which date format?",
            "--body",
            "ISO or local dates?",
            "--what-attempted",
            "Compared sample rows",
            "--evidence",
            "artifact:notes/samples.txt",
            "--assistance-needed",
            "Requester decision",
            "--owner-id",
            "customer.alpha",
            "--confirm",
            "--json",
        ],
    );
    let q_id = question["data"]["id"].as_str().unwrap().to_string();
    let answered = run(
        &profile,
        &[
            "orders",
            "issue-status",
            &order_id,
            &q_id,
            "--state",
            "answered",
            "--expected-revision",
            "1",
            "--note",
            "ISO-8601 UTC is canonical",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(answered["data"]["status"], "answered");
    let blocker = run(
        &profile,
        &[
            "orders",
            "issue-add",
            &order_id,
            "--kind",
            "blocker",
            "--title",
            "Glossary is missing",
            "--body",
            "No glossary was supplied.",
            "--what-attempted",
            "Searched the shared drawer",
            "--prevents-progress",
            "Cannot finalize terminology",
            "--evidence",
            "artifact:notes/search.txt",
            "--assistance-needed",
            "Glossary or approval to propose one",
            "--alternatives",
            "Draft glossary for review",
            "--confirm",
            "--json",
        ],
    );
    let b_id = blocker["data"]["id"].as_str().unwrap().to_string();
    let resolved = run(
        &profile,
        &[
            "orders",
            "issue-status",
            &order_id,
            &b_id,
            "--state",
            "resolved",
            "--expected-revision",
            "1",
            "--note",
            "Glossary supplied",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(resolved["data"]["status"], "resolved");
    let issues_doc = run(
        &profile,
        &["orders", "doc-read", &order_id, "issues", "--json"],
    );
    let issues_text = issues_doc["data"]["content"].as_str().unwrap();
    assert!(issues_text.contains(&q_id));
    assert!(issues_text.contains("ISO-8601 UTC is canonical"));
    assert!(issues_text.contains("What was attempted"));
    assert!(issues_text.contains("Glossary supplied"));
    let issue_list = run(&profile, &["orders", "issues", &order_id, "--json"]);
    assert_eq!(issue_list["data"]["open_questions"], 0);
    assert_eq!(issue_list["data"]["open_blockers"], 0);
    assert_eq!(issue_list["data"]["issues"].as_array().unwrap().len(), 2);
    let get = run(&profile, &["orders", "show", &order_id, "--json"]);
    assert_eq!(get["data"]["order"]["state"], "active");
    assert!(get["data"]["order"]["outcome"].is_null());
    // External edit of a managed block via ordinary artifact write is detected and reconciled.
    let read = run(
        &profile,
        &["orders", "doc-read", &order_id, "assignment", "--json"],
    );
    let current = read["data"]["content"].as_str().unwrap().to_string();
    let rev = read["data"]["summary"]["artifact_revision"]
        .as_u64()
        .unwrap();
    let tampered = tamper(&current, "assignment", "MANUAL CLI OVERRIDE");
    let tampered_path = root.path().join("tampered_assignment.md");
    std::fs::write(&tampered_path, &tampered).unwrap();
    run(
        &profile,
        &[
            "orders",
            "write",
            &order_id,
            "Assignment.md",
            "--content-file",
            tampered_path.to_str().unwrap(),
            "--expected-revision",
            &rev.to_string(),
            "--summary",
            "external editor",
            "--confirm",
            "--json",
        ],
    );
    let sync = run(
        &profile,
        &[
            "orders",
            "doc-sync",
            &order_id,
            "assignment",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(sync["data"]["changed"], false);
    assert_eq!(sync["data"]["open_conflicts"], 1);
    assert!(
        sync["data"]["preserved_blocks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "assignment")
    );
    let conflicted = run(
        &profile,
        &["orders", "doc-read", &order_id, "assignment", "--json"],
    );
    assert!(
        conflicted["data"]["content"]
            .as_str()
            .unwrap()
            .contains("MANUAL CLI OVERRIDE")
    );
    assert_eq!(conflicted["data"]["conflicts"].as_array().unwrap().len(), 1);
    let conflict_id = conflicted["data"]["conflicts"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let resolved = run(
        &profile,
        &[
            "orders",
            "doc-resolve",
            &order_id,
            "assignment",
            &conflict_id,
            "--resolution",
            "accept_generated",
            "--confirm",
            "--json",
        ],
    );
    assert!(
        resolved["data"]["content"]
            .as_str()
            .unwrap()
            .contains("Překlad příručky")
    );
    assert!(
        resolved["data"]["content"]
            .as_str()
            .unwrap()
            .contains("## Reconciled manual notes")
    );
    assert!(
        resolved["data"]["content"]
            .as_str()
            .unwrap()
            .contains("MANUAL CLI OVERRIDE")
    );
    assert_eq!(resolved["data"]["summary"]["open_conflicts"], 0);
    let clean = run(
        &profile,
        &["orders", "doc-sync", &order_id, "--confirm", "--json"],
    );
    assert_eq!(clean["data"]["changed_documents"], 0);
    assert_eq!(clean["data"]["total_open_conflicts"], 0);
    // Optional lifecycle and template variant on explicit creation.
    let readme = run(
        &profile,
        &[
            "orders",
            "doc-create",
            &order_id,
            "readme",
            "--template-variant",
            "translation",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(readme["data"]["summary"]["availability"], "available");
    assert_eq!(readme["data"]["summary"]["template_variant"], "translation");
    let removed = run(
        &profile,
        &[
            "orders",
            "doc-remove",
            &order_id,
            "readme",
            "--reason",
            "small order",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(removed["data"]["availability"], "removed_intentionally");
    let removed_read = run_fail(
        &profile,
        &["orders", "doc-read", &order_id, "readme", "--json"],
    );
    assert_eq!(removed_read["error"]["code"], "order_document_removed");
    run(
        &profile,
        &["orders", "doc-sync", &order_id, "--confirm", "--json"],
    );
    let docs = run(&profile, &["orders", "docs", &order_id, "--json"]);
    assert_eq!(
        docs["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["doc_key"] == "readme")
            .unwrap()["availability"],
        "removed_intentionally"
    );
    let restored = run(
        &profile,
        &[
            "orders",
            "doc-create",
            &order_id,
            "readme",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(restored["data"]["summary"]["availability"], "available");
    let change_log = run(
        &profile,
        &[
            "orders",
            "doc-create",
            &order_id,
            "change_log",
            "--confirm",
            "--json",
        ],
    );
    assert!(
        change_log["data"]["content"]
            .as_str()
            .unwrap()
            .contains("block=\"revisions\"")
    );
    // Handover brief and export include documents and structured issues in this order only.
    let brief = run(
        &profile,
        &[
            "orders",
            "handover-brief",
            &order_id,
            "--max-bytes",
            "1500",
            "--json",
        ],
    );
    assert!(
        brief["data"]["content"]
            .as_str()
            .unwrap()
            .contains(&order_id)
    );
    assert!(brief["data"]["content"].as_str().unwrap().len() <= 1800);
    let export = run(&profile, &["orders", "export", &order_id, "--json"]);
    assert_eq!(export["data"]["documents"].as_array().unwrap().len(), 10);
    let export_text = export.to_string();
    assert!(export_text.contains("Překlad příručky"));
    assert!(export_text.contains("العربية"));
    assert!(export_text.contains(&q_id));
    assert!(export_text.contains("ISO-8601 UTC is canonical"));
    let assignment_export = export["data"]["documents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|doc| doc["summary"]["doc_key"] == "assignment")
        .unwrap();
    assert_eq!(assignment_export["summary"]["template_version"], 1);
    assert!(
        assignment_export["content"]
            .as_str()
            .unwrap()
            .contains("## Reconciled manual notes")
    );
    // Shared drawer files are stable across separate CLI invocations.
    let hex = order_id.strip_prefix("ord:").unwrap();
    let drawer = profile
        .join("orders")
        .join(format!("ord_{hex}"))
        .join("drawer");
    for file in [
        "Assignment.md",
        "ImplementationPlan.md",
        "ImplementationStatus.md",
        "Decisions.md",
        "Issues.md",
        "DevelopmentHandoff.md",
        "README.md",
        "ChangeLog.md",
    ] {
        assert!(drawer.join(file).exists(), "missing {file}");
    }
    assert!(!root.path().join("outside.md").exists());
    let _ = new_rev;
}
