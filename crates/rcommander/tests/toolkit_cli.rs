//! Separate-process owner CLI acceptance test for KIT.1 activity toolkits.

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
fn owner_cli_toolkit_prepare_inspect_pin_activity_presets_and_confirmation() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    let project = root.path().join("project");
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(
        project.join("Cargo.toml"),
        "[package]\nname = \"kit1-cli-fixture\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(project.join("src/main.rs"), "fn main() {}\n").unwrap();
    let project_str = project.to_string_lossy().to_string();
    let inventory = run(&profile, &["toolkit", "inventory", "--json"]);
    assert_eq!(inventory["ok"], true);
    assert_eq!(
        inventory["data"]["inventory"]["external_collaboration_operations"],
        30
    );
    assert!(
        inventory["data"]["inventory"]["file_manager_mcp_tools"]
            .as_u64()
            .unwrap()
            >= 15
    );
    let search = run(
        &profile,
        &["toolkit", "search", "--query", "git_status", "--json"],
    );
    assert!(
        search["data"]["matches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == "file_manager_mcp__git_status")
    );
    let no_confirm = run_fail(
        &profile,
        &[
            "toolkit",
            "prepare",
            "--text",
            "Please prepare Git tools.",
            "--json",
        ],
    );
    assert_eq!(no_confirm["error"]["code"], "usage");
    let prepared = run(
        &profile,
        &[
            "toolkit",
            "prepare",
            "--project",
            &project_str,
            "--text",
            "Please prepare filesystem, Git and Rust development tools for this project.",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(prepared["ok"], true);
    assert_eq!(prepared["data"]["inference_used"], false);
    assert_eq!(prepared["data"]["executed_tools"], false);
    assert_eq!(prepared["data"]["permissions_changed"], false);
    let tools = prepared["data"]["toolkit"]["effective_tools"]
        .as_array()
        .unwrap();
    assert!(
        tools
            .iter()
            .any(|tool| tool["id"] == "file_manager_mcp__git_status")
    );
    assert!(tools.iter().any(|tool| {
        tool["families"]
            .as_array()
            .unwrap()
            .iter()
            .any(|family| family == "rust_development")
    }));
    let inspect = run(
        &profile,
        &["toolkit", "inspect", "--project", &project_str, "--json"],
    );
    assert!(
        inspect["data"]["toolkit"]["available_tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| id == "file_manager_mcp__list_directory")
    );
    let pin = run(
        &profile,
        &[
            "toolkit",
            "pin",
            "--project",
            &project_str,
            "--tool-id",
            "file_manager_mcp__list_directory",
            "--confirm",
            "--json",
        ],
    );
    assert!(
        pin["data"]["toolkit"]["pinned_tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| id == "file_manager_mcp__list_directory")
    );
    let switched = run(
        &profile,
        &[
            "toolkit",
            "switch-activity",
            "--project",
            &project_str,
            "--activity",
            "docs",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(switched["data"]["toolkit"]["activity_id"], "docs");
    assert_eq!(
        switched["data"]["toolkit"]["effective_tools"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let read_only = run(
        &profile,
        &[
            "toolkit",
            "prepare",
            "--project",
            &project_str,
            "--activity",
            "docs",
            "--text",
            "I need filesystem tools, but read-only.",
            "--confirm",
            "--json",
        ],
    );
    let read_only_tools = read_only["data"]["toolkit"]["effective_tools"]
        .as_array()
        .unwrap();
    assert!(!read_only_tools.is_empty());
    assert!(
        read_only_tools
            .iter()
            .all(|tool| tool["danger"] == "read_only")
    );
    let missing = run(
        &profile,
        &[
            "toolkit",
            "prepare",
            "--project",
            &project_str,
            "--activity",
            "translation",
            "--text",
            "Please prepare document and translation tools.",
            "--confirm",
            "--json",
        ],
    );
    assert!(
        missing["data"]["missing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["token"] == "translation")
    );
    let recommended = run(
        &profile,
        &[
            "toolkit",
            "recommend",
            "--project",
            &project_str,
            "--activity",
            "planning",
            "--text",
            "document tools",
            "--max-batch",
            "4",
            "--confirm",
            "--json",
        ],
    );
    let rec = &recommended["data"]["recommendation"];
    assert!((3..=4).contains(&rec["tools"].as_array().unwrap().len()));
    let tool_id = rec["tools"][0]["tool_id"].as_str().unwrap();
    let accepted = run(
        &profile,
        &[
            "toolkit",
            "accept-recommendation",
            "--project",
            &project_str,
            "--activity",
            "planning",
            "--recommendation",
            rec["id"].as_str().unwrap(),
            "--tool-id",
            tool_id,
            "--confirm",
            "--json",
        ],
    );
    assert!(
        accepted["data"]["added"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == tool_id)
    );
    let saved = run(
        &profile,
        &[
            "toolkit",
            "save-preset",
            "--project",
            &project_str,
            "--preset",
            "cli-core",
            "--tool",
            "file_manager_mcp__git_status",
            "--confirm",
            "--json",
        ],
    );
    assert!(
        saved["data"]["presets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|preset| preset["name"] == "cli-core")
    );
    let applied = run(
        &profile,
        &[
            "toolkit",
            "apply-preset",
            "--project",
            &project_str,
            "--activity",
            "fresh",
            "--preset",
            "cli-core",
            "--confirm",
            "--json",
        ],
    );
    assert!(
        applied["data"]["added"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| id == "file_manager_mcp__git_status")
    );
    let presets = run(
        &profile,
        &[
            "toolkit",
            "list-presets",
            "--project",
            &project_str,
            "--json",
        ],
    );
    assert!(
        presets["data"]["presets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|preset| preset["name"] == "cli-core")
    );
    run(
        &profile,
        &[
            "toolkit",
            "delete-preset",
            "--project",
            &project_str,
            "--preset",
            "cli-core",
            "--confirm",
            "--json",
        ],
    );
    let metrics = run(
        &profile,
        &["toolkit", "metrics", "--project", &project_str, "--json"],
    );
    assert!(
        metrics["data"]["metrics"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["selected"].as_u64().unwrap() >= 1)
    );
    assert_eq!(
        std::fs::read_to_string(project.join("src/main.rs")).unwrap(),
        "fn main() {}\n"
    );
}
