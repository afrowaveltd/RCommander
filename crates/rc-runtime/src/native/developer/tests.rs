//! What the developer tools answer, and what they refuse to do.

use super::*;

fn project() -> (tempfile::TempDir, Arc<DeveloperTools>) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src").join("main.rs"),
        "fn main() {\n    let x = 1;\n}\n",
    )
    .unwrap();
    std::fs::write(root.join("README.md"), "# Project\n").unwrap();
    let scope = Arc::new(ProjectScope::new("task", [&root]).expect("a scope"));
    let tools = Arc::new(DeveloperTools::new(scope, dir.path().join("backups")));
    (dir, tools)
}

fn tool(tools: &Arc<DeveloperTools>, name: &str) -> Arc<dyn NativeTool> {
    tools
        .clone()
        .tools()
        .into_iter()
        .find(|tool| tool.name() == name)
        .expect("the tool exists")
}

#[test]
fn the_four_tools_are_offered_with_the_effects_they_have() {
    let (_dir, tools) = project();
    // The fixture declares no build or test command, so the runner is not offered at all: a tool
    // that could only answer "nothing here" is worse than its absence.
    let names: Vec<&str> = tools.tools().iter().map(|t| t.name()).collect();
    assert_eq!(
        names,
        [
            "find_project_files",
            "search_project",
            "read_project_lines",
            "apply_project_patch"
        ]
    );
    // Only the patch may change something, and only the runner may run something.
    let patch = tool(&tools, PATCH_TOOL);
    assert_eq!(patch.danger(), Danger::Mutating);
    // Running a project's code is the most consequential of them, and it says so.
    let runner = DeveloperTools::new(
        Arc::new(ProjectScope::new("task", [std::env::temp_dir()]).unwrap()),
        std::env::temp_dir().join("backups"),
    );
    let declarer = tempfile::tempdir().unwrap();
    std::fs::write(declarer.path().join("Cargo.toml"), "[package]\n").unwrap();
    let with_commands = DeveloperTools::new(
        Arc::new(ProjectScope::new("task", [declarer.path()]).unwrap()),
        declarer.path().join("backups"),
    );
    assert_eq!(
        with_commands
            .tools()
            .iter()
            .find(|tool| tool.name() == RUN_TOOL)
            .expect("the runner is offered")
            .danger(),
        Danger::Destructive
    );
    drop(runner);
    for read_only in [FIND_TOOL, SEARCH_TOOL, READ_TOOL] {
        assert_eq!(tool(&tools, read_only).danger(), Danger::ReadOnly);
    }
}

#[test]
fn a_patch_declares_the_exact_write_it_will_perform() {
    let (_dir, tools) = project();
    let patch = tool(&tools, PATCH_TOOL);
    let declared = patch
        .declared_effect(&json!({ "path": "src/main.rs", "revision": "r", "edits": [] }))
        .expect("a declared effect");
    assert_eq!(declared.operation, Operation::Write);
    // The policy checks canonical paths against canonical roots, so the declaration is resolved:
    // a relative spelling would name a different file (or none) to the checker.
    assert!(declared.resource.is_absolute(), "{:?}", declared.resource);
    assert!(
        declared.resource.ends_with("src/main.rs"),
        "{:?}",
        declared.resource
    );
    // A path that does not resolve inside the scope declares nothing.
    assert!(
        patch
            .declared_effect(&json!({ "path": "../outside.txt", "revision": "r", "edits": [] }))
            .is_none()
    );
    // The read-only tools declare nothing: an undeclared call keeps the conservative mapping.
    for read_only in [FIND_TOOL, SEARCH_TOOL, READ_TOOL] {
        assert!(
            tool(&tools, read_only)
                .declared_effect(&json!({ "path": "src/main.rs" }))
                .is_none()
        );
    }
}

#[test]
fn the_tools_read_the_project_through_the_scope() {
    let (_dir, tools) = project();
    let found = tool(&tools, FIND_TOOL)
        .call(&json!({ "pattern": "rs" }))
        .unwrap();
    assert_eq!(found["files"][0]["path"], "src/main.rs");
    assert_eq!(found["truncated"], false);

    let searched = tool(&tools, SEARCH_TOOL)
        .call(&json!({ "query": "let x" }))
        .unwrap();
    assert_eq!(searched["hits"][0]["path"], "src/main.rs");
    assert_eq!(searched["hits"][0]["line"], 2);

    let read = tool(&tools, READ_TOOL)
        .call(&json!({ "path": "src/main.rs", "lines": 2 }))
        .unwrap();
    assert_eq!(read["first_line"], 1);
    assert_eq!(read["last_line"], 2);
    assert_eq!(read["total_lines"], 3);
    assert_eq!(read["encoding"], "utf-8");
    assert!(!read["revision"].as_str().unwrap().is_empty());
}

#[test]
fn a_read_or_edit_outside_the_project_is_refused_with_a_sentence() {
    let (dir, tools) = project();
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, "elsewhere").unwrap();
    let read = tool(&tools, READ_TOOL)
        .call(&json!({ "path": outside.to_string_lossy() }))
        .unwrap_err();
    assert!(read.contains("outside the folders"), "{read}");

    let patched = tool(&tools, PATCH_TOOL)
        .call(&json!({
            "path": outside.to_string_lossy(),
            "revision": "whatever",
            "edits": [{ "find": "elsewhere", "replace": "gone" }]
        }))
        .unwrap_err();
    assert!(patched.contains("outside the folders"), "{patched}");
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "elsewhere");
}

#[test]
fn a_patch_needs_the_revision_the_file_actually_has() {
    let (_dir, tools) = project();
    let read = tool(&tools, READ_TOOL)
        .call(&json!({ "path": "src/main.rs" }))
        .unwrap();
    let revision = read["revision"].as_str().unwrap().to_string();
    let patched = tool(&tools, PATCH_TOOL)
        .call(&json!({
            "path": "src/main.rs",
            "revision": revision,
            "edits": [{ "find": "let x = 1;", "replace": "let x = 2;" }]
        }))
        .unwrap();
    assert_eq!(patched["applied"], 1);
    assert!(patched["diff"].as_str().unwrap().contains("let x = 2;"));

    // The revision that was just replaced is stale the moment the file is written, so a second
    // edit must be made against the new one.
    let stale = tool(&tools, PATCH_TOOL)
        .call(&json!({
            "path": "src/main.rs",
            "revision": revision,
            "edits": [{ "find": "let x = 2;", "replace": "let x = 3;" }]
        }))
        .unwrap_err();
    assert!(stale.contains("changed since it was read"), "{stale}");
    let again = tool(&tools, PATCH_TOOL)
        .call(&json!({
            "path": "src/main.rs",
            "revision": patched["revision"].as_str().unwrap(),
            "edits": [{ "find": "let x = 2;", "replace": "let x = 3;" }]
        }))
        .unwrap();
    assert_eq!(again["applied"], 1);
}

#[test]
fn arguments_the_schema_does_not_describe_are_refused() {
    let (_dir, tools) = project();
    for (name, arguments) in [
        (FIND_TOOL, json!({ "glob": "*.rs" })),
        (SEARCH_TOOL, json!({ "query": "x", "recursive": true })),
        (READ_TOOL, json!({ "path": "src/main.rs", "offset": 4 })),
        (
            PATCH_TOOL,
            json!({ "path": "src/main.rs", "revision": "r", "edits": [], "force": true }),
        ),
    ] {
        let refused = tool(&tools, name).call(&arguments).unwrap_err();
        assert!(refused.contains("Unsupported"), "{name}: {refused}");
    }
    // A missing required argument is its own clear sentence.
    assert!(
        tool(&tools, SEARCH_TOOL)
            .call(&json!({}))
            .unwrap_err()
            .contains("required")
    );
    assert!(
        tool(&tools, PATCH_TOOL)
            .call(&json!({ "path": "src/main.rs" }))
            .unwrap_err()
            .contains("required")
    );
}

#[test]
fn the_runner_offers_only_what_the_project_declares() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    std::fs::create_dir_all(&root).unwrap();
    let backups = dir.path().join("backups");

    // Nothing declared: there is no runner to offer.
    let bare = Arc::new(DeveloperTools::new(
        Arc::new(ProjectScope::new("task", [&root]).unwrap()),
        backups.clone(),
    ));
    assert!(bare.commands().is_empty());
    assert!(bare.tools().iter().all(|entry| entry.name() != RUN_TOOL));

    // A Cargo.toml declares exactly two, and the schema offers exactly those identities.
    std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
    let cargo = Arc::new(DeveloperTools::new(
        Arc::new(ProjectScope::new("task", [&root]).unwrap()),
        backups,
    ));
    let runner = tool(&cargo, RUN_TOOL);
    let schema: Value = serde_json::from_str(&runner.definition().input_schema).unwrap();
    assert_eq!(
        schema["properties"]["command"]["enum"],
        json!(["cargo-test", "cargo-build"])
    );

    // It declares an execution, with the exact command line, so the policy sees what would run.
    let declared = runner
        .declared_effect(&json!({ "command": "cargo-test" }))
        .expect("a declared effect");
    assert_eq!(declared.operation, Operation::Execute);
    assert_eq!(declared.resource, PathBuf::from("cargo test --quiet"));
    assert!(
        runner
            .declared_effect(&json!({ "command": "make-test" }))
            .is_none()
    );

    // A command this project does not declare is refused, and so is an argument the schema omits.
    assert!(
        runner
            .call(&json!({ "command": "make-test" }))
            .unwrap_err()
            .contains("not a command this project declares")
    );
    assert!(
        runner
            .call(&json!({ "command": "cargo-test", "args": ["--all"] }))
            .unwrap_err()
            .contains("Unsupported")
    );
}
