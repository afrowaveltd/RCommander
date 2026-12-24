//! What the developer tools answer, and what they refuse to do.

use super::*;
use crate::native::BUILTIN_SERVER;
use rc_core::policy::{DenySet, Grant, Operation, Policy, Profile};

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
    let tools = Arc::new(DeveloperTools::new(
        scope,
        dir.path().join("backups"),
        DenySet::default(),
    ));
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
fn the_seven_tools_are_offered_with_the_effects_they_have() {
    let (_dir, tools) = project();
    // The fixture declares no build or test command, so the runner is not offered at all: a tool
    // that could only answer "nothing here" is worse than its absence.
    let names: Vec<&str> = tools.tools().iter().map(|t| t.name()).collect();
    assert_eq!(
        names,
        [
            "find_project_files",
            "list_project_directory",
            "search_project",
            "read_project_lines",
            "apply_project_patch",
            "create_project_text_file",
            "create_project_directory"
        ]
    );
    // Only the patch and the creates may change something, and only the runner may run something.
    let patch = tool(&tools, PATCH_TOOL);
    assert_eq!(patch.danger(), Danger::Mutating);
    let create = tool(&tools, CREATE_TOOL);
    assert_eq!(create.danger(), Danger::Mutating);
    let create_dir = tool(&tools, CREATE_DIR_TOOL);
    assert_eq!(create_dir.danger(), Danger::Mutating);
    assert_eq!(tool(&tools, LIST_TOOL).danger(), Danger::ReadOnly);
    // Running a project's code is the most consequential of them, and it says so.
    let runner = DeveloperTools::new(
        Arc::new(ProjectScope::new("task", [std::env::temp_dir()]).unwrap()),
        std::env::temp_dir().join("backups"),
        DenySet::default(),
    );
    let declarer = tempfile::tempdir().unwrap();
    std::fs::write(declarer.path().join("Cargo.toml"), "[package]\n").unwrap();
    let with_commands = DeveloperTools::new(
        Arc::new(ProjectScope::new("task", [declarer.path()]).unwrap()),
        declarer.path().join("backups"),
        DenySet::default(),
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
    // A read declares the exact file it reads. This changed with the deny-list work: an
    // undeclared read-only call is admitted with no policy check at all, so a read that named no
    // resource could never be caught by the owner's deny list.
    let read = tool(&tools, READ_TOOL)
        .declared_effect(&json!({ "path": "src/main.rs" }))
        .expect("a declared read");
    assert_eq!(read.operation, Operation::Read);
    assert!(
        read.resource.ends_with("src/main.rs"),
        "{:?}",
        read.resource
    );
    assert!(
        tool(&tools, READ_TOOL)
            .declared_effect(&json!({ "path": "../outside.txt" }))
            .is_none(),
        "an unresolvable path declares no guess"
    );
    // The two tools that read the whole project declare the root they walk. Their per-file answer
    // comes from the deny list the walk carries, because one declared effect names one resource.
    let root = tools.scope().roots()[0].clone();
    for whole_project in [FIND_TOOL, SEARCH_TOOL] {
        let declared = tool(&tools, whole_project)
            .declared_effect(&json!({}))
            .expect("a declared read of the project");
        assert_eq!(declared.operation, Operation::Read);
        assert_eq!(declared.resource, root);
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
fn a_directory_listing_shows_empty_folders_and_entry_information() {
    let (dir, tools) = project();
    std::fs::create_dir(dir.path().join("project").join("empty")).unwrap();
    let listing = tool(&tools, LIST_TOOL)
        .call(&json!({}))
        .expect("the root lists");
    let entries = listing["entries"].as_array().unwrap();
    let names: Vec<&str> = entries
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"empty"), "{names:?}");
    assert!(names.contains(&"README.md"), "{names:?}");
    let empty = entries
        .iter()
        .find(|entry| entry["name"] == "empty")
        .unwrap();
    assert_eq!(empty["kind"], "directory");
    assert_eq!(empty["size"], 0);
    let readme = entries
        .iter()
        .find(|entry| entry["name"] == "README.md")
        .unwrap();
    assert_eq!(readme["kind"], "file");
    assert!(readme["size"].as_u64().unwrap() > 0);
    assert!(readme["modified"].as_u64().is_some());
    // The empty folder is listed, and listing it answers with no entries rather than an error.
    let inside = tool(&tools, LIST_TOOL)
        .call(&json!({ "path": "empty" }))
        .expect("an empty folder lists");
    assert!(inside["entries"].as_array().unwrap().is_empty());
}

#[test]
fn a_new_directory_is_created_once_without_replacing_anything() {
    let (_dir, tools) = project();
    let outcome = tool(&tools, CREATE_DIR_TOOL)
        .call(&json!({ "path": "scripts" }))
        .expect("the folder is created");
    assert_eq!(outcome["created"], true);
    assert_eq!(outcome["path"], "scripts");
    let again = tool(&tools, CREATE_DIR_TOOL).call(&json!({ "path": "scripts" }));
    assert!(
        again.is_err(),
        "a create must never reuse an existing folder"
    );
    assert!(
        tool(&tools, CREATE_DIR_TOOL)
            .call(&json!({ "path": "../outside" }))
            .is_err()
    );
}

#[test]
fn a_new_text_file_is_created_once_and_can_be_read_back() {
    let (_dir, tools) = project();
    let create = tool(&tools, CREATE_TOOL);
    let outcome = create
        .call(&json!({ "path": "hello.txt", "content": "hello workspace\n" }))
        .expect("the file is created");
    assert_eq!(outcome["created"], true);
    assert_eq!(outcome["bytes"], 16);
    assert_eq!(outcome["path"], "hello.txt");
    let read = tool(&tools, READ_TOOL)
        .call(&json!({ "path": "hello.txt", "first_line": 1, "lines": 5 }))
        .expect("the new file is readable");
    assert_eq!(outcome["revision"], read["revision"]);
    assert!(
        read["text"]
            .as_str()
            .unwrap_or_default()
            .contains("hello workspace")
    );
}

#[test]
fn an_existing_file_is_not_replaced_by_create() {
    let (_dir, tools) = project();
    let before = std::fs::read_to_string(tools.scope().roots()[0].join("README.md")).unwrap();
    let outcome = tool(&tools, CREATE_TOOL).call(&json!({
        "path": "README.md",
        "content": "replaced\n"
    }));
    assert!(outcome.is_err(), "a create must never overwrite");
    let after = std::fs::read_to_string(tools.scope().roots()[0].join("README.md")).unwrap();
    assert_eq!(after, before);
}

#[test]
fn a_create_cannot_leave_the_project_scope() {
    let (dir, tools) = project();
    let create = tool(&tools, CREATE_TOOL);
    for path in [
        "../outside.txt",
        "/tmp/outside.txt",
        "sub/../../outside.txt",
    ] {
        assert!(
            create
                .call(&json!({ "path": path, "content": "x" }))
                .is_err(),
            "{path} must be refused"
        );
    }
    assert!(!dir.path().join("outside.txt").exists());
}

#[cfg(unix)]
#[test]
fn a_create_cannot_follow_a_symlinked_parent_out_of_the_scope() {
    let (dir, tools) = project();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), dir.path().join("project").join("link")).unwrap();
    let outcome = tool(&tools, CREATE_TOOL).call(&json!({
        "path": "link/escape.txt",
        "content": "x"
    }));
    assert!(outcome.is_err(), "a link out of the scope is refused");
    assert!(!outside.path().join("escape.txt").exists());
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
        DenySet::default(),
    ));
    assert!(bare.commands().is_empty());
    assert!(bare.tools().iter().all(|entry| entry.name() != RUN_TOOL));

    // A Cargo.toml declares exactly two, and the schema offers exactly those identities.
    std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
    let cargo = Arc::new(DeveloperTools::new(
        Arc::new(ProjectScope::new("task", [&root]).unwrap()),
        backups,
        DenySet::default(),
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

/// A project with two protected paths inside it: a folder and a single file.
fn project_with_secrets() -> (tempfile::TempDir, std::path::PathBuf, Arc<DeveloperTools>) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    std::fs::create_dir_all(root.join("secrets")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("secrets").join("key.txt"), "SUPER-SECRET-VALUE\n").unwrap();
    std::fs::write(root.join("credentials.env"), "SUPER-SECRET-VALUE\n").unwrap();
    std::fs::write(root.join("src").join("main.rs"), "fn main() { hello(); }\n").unwrap();
    std::fs::write(root.join("README.md"), "# Notes\n").unwrap();
    let scope = Arc::new(ProjectScope::new("task", [&root]).unwrap());
    let denials = DenySet::resolved([root.join("secrets"), root.join("credentials.env")]);
    let tools = Arc::new(DeveloperTools::new(
        scope,
        dir.path().join("backups"),
        denials,
    ));
    (dir, root, tools)
}

/// One tool call through the real broker, with a policy and no network.
fn brokered(
    tools: &Arc<DeveloperTools>,
    policy: &Policy,
    name: &str,
    arguments: Value,
) -> crate::broker::ToolOutcome {
    struct Silent;
    impl crate::broker::AuditSink for Silent {
        fn record(
            &mut self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: rc_core::audit::Verdict,
            _: &str,
        ) {
        }
    }
    let request = crate::broker::ToolCallRequest {
        request_id: "test".into(),
        server: BUILTIN_SERVER.into(),
        tool: name.into(),
        arguments,
        danger: Some(tool(tools, name).danger()),
        reaches_network: false,
        trust: rc_core::mcptools::ToolTrust::Allow,
        approved_once: false,
        model: "test".into(),
        connection_id: None,
        nested: None,
    };
    let mut audit = Silent;
    crate::broker::ToolBroker::new(crate::native::NativeTools::new(tools.tools())).call_with_clock(
        policy,
        &mut audit,
        &request,
        || 1_700_000_000,
        || Ok(()),
    )
}

#[test]
fn a_denied_folder_is_not_listed_searched_or_named() {
    let (_dir, root, tools) = project_with_secrets();
    // The listing names neither the folder nor the file, and counts what it skipped.
    let found = tool(&tools, FIND_TOOL)
        .call(&json!({ "pattern": "" }))
        .unwrap();
    let paths: Vec<&str> = found["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    assert!(paths.contains(&"README.md"), "{paths:?}");
    assert!(paths.contains(&"src/main.rs"), "{paths:?}");
    assert!(
        !paths.iter().any(|path| path.starts_with("secrets")),
        "{paths:?}"
    );
    assert!(!paths.contains(&"credentials.env"), "{paths:?}");
    assert_eq!(found["denied"], 2);

    // The search reads nothing under either, and its answer does not even name them.
    let search = tool(&tools, SEARCH_TOOL)
        .call(&json!({ "query": "SUPER-SECRET-VALUE" }))
        .unwrap();
    assert_eq!(search["hits"], json!([]));
    assert_eq!(search["denied"], 2);
    let answer = search.to_string();
    assert!(!answer.contains("secrets"), "{answer}");
    assert!(!answer.contains("credentials"), "{answer}");

    // An allowed file is still searched, so this is a deny list and not a blanket refusal.
    let allowed = tool(&tools, SEARCH_TOOL)
        .call(&json!({ "query": "hello" }))
        .unwrap();
    assert_eq!(allowed["hits"][0]["path"], "src/main.rs", "{allowed}");

    // The tools also know the answer without a caller passing it: this is the wiring the app uses.
    let denied_path = root.join("secrets").join("key.txt");
    let canonical = std::fs::canonicalize(&denied_path).unwrap_or(denied_path);
    assert!(tools.denials().denies(&canonical));
}

#[test]
fn the_broker_checks_a_read_tool_against_the_deny_list_and_lets_a_grant_cover_the_project() {
    let (_dir, root, tools) = project_with_secrets();
    let mut policy = Policy {
        profile: Profile::User,
        ..Policy::default()
    };
    policy.deny_paths.push(root.join("secrets"));
    policy.grant(
        Grant::new(
            "task",
            "the task's folder",
            &[Operation::Read, Operation::Write],
        )
        .root(&root),
    );

    // A find is a read of the project, and the receipt says so.
    match brokered(&tools, &policy, FIND_TOOL, json!({})) {
        crate::broker::ToolOutcome::Ran { receipt, .. } => {
            assert_eq!(receipt.checked, vec![Operation::Read]);
            assert!(
                receipt
                    .grant
                    .as_deref()
                    .is_some_and(|grant| grant.contains("task")),
                "the project grant covered it: {:?}",
                receipt.grant
            );
        }
        other => panic!("the find was not admitted: {other:?}"),
    }

    // An explicit read of an allowed file runs; the same read inside the denied folder does not,
    // even though the grant covers the folder that contains it.
    assert!(matches!(
        brokered(&tools, &policy, READ_TOOL, json!({ "path": "src/main.rs" })),
        crate::broker::ToolOutcome::Ran { .. }
    ));
    match brokered(
        &tools,
        &policy,
        READ_TOOL,
        json!({ "path": "secrets/key.txt" }),
    ) {
        crate::broker::ToolOutcome::Denied { denial, .. } => {
            assert_eq!(denial.reason, rc_core::policy::DenialReason::Denied);
            assert!(denial.message.contains("deny list"), "{}", denial.message);
        }
        other => panic!("a denied file was read: {other:?}"),
    }

    // A write into the same folder is refused the same way: the deny list is not a read rule.
    assert!(matches!(
        brokered(
            &tools,
            &policy,
            PATCH_TOOL,
            json!({ "path": "secrets/key.txt", "revision": "r", "edits": [] })
        ),
        crate::broker::ToolOutcome::Denied { .. }
    ));

    // The deny list wins over the grant for the whole project too.
    let mut root_denied = policy.clone();
    root_denied.deny_paths.push(root.clone());
    assert!(matches!(
        brokered(&tools, &root_denied, FIND_TOOL, json!({})),
        crate::broker::ToolOutcome::Denied { .. }
    ));
}
