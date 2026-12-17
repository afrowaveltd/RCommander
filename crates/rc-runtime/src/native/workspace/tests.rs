use super::*;
use serde_json::json;

fn tool(parent: &Path, project: Option<PathBuf>) -> WorkspaceRequestTool {
    WorkspaceRequestTool::new(WorkspaceRequestContext::new(parent, project))
}

fn call(tool: &WorkspaceRequestTool, name: &str) -> Value {
    tool.call(&json!({ "name": name })).expect("a proposal")
}

#[test]
fn a_new_name_is_only_proposed_and_not_created() {
    let dir = tempfile::tempdir().unwrap();
    let request = tool(dir.path(), None);

    let proposal = call(&request, "notes");

    assert_eq!(proposal["status"], "approval_required");
    assert_eq!(proposal["exists"], false);
    assert_eq!(proposal["inside_project"], false);
    assert_eq!(
        proposal["path"],
        dir.path().join("notes").display().to_string()
    );
    assert!(
        !dir.path().join("notes").exists(),
        "a proposal must not create anything"
    );
}

#[test]
fn path_separators_and_parent_names_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let request = tool(dir.path(), None);
    for name in [
        "",
        " ",
        ".",
        "..",
        "a/b",
        "a\\b",
        "notes.",
        "notes ",
        "with\0nul",
    ] {
        assert!(
            request.call(&json!({ "name": name })).is_err(),
            "{name:?} must not become a proposal"
        );
    }
}

#[test]
fn windows_reserved_names_are_refused_everywhere() {
    let dir = tempfile::tempdir().unwrap();
    let request = tool(dir.path(), None);
    for name in ["CON", "con.txt", "NUL", "COM1", "lpt9", "CLOCK$"] {
        assert!(
            request.call(&json!({ "name": name })).is_err(),
            "{name:?} must not become a proposal"
        );
    }
}

#[test]
fn an_existing_entry_is_reported_and_not_hidden() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("notes")).unwrap();
    let request = tool(dir.path(), None);

    let proposal = call(&request, "notes");

    assert_eq!(proposal["exists"], true);
    assert_eq!(proposal["status"], "approval_required");
}

#[test]
fn a_project_grant_proposes_inside_the_project_root() {
    let project = tempfile::tempdir().unwrap();
    let private = tempfile::tempdir().unwrap();
    let request = tool(private.path(), Some(project.path().to_path_buf()));

    let proposal = call(&request, "notes");

    assert_eq!(proposal["inside_project"], true);
    assert_eq!(
        proposal["path"],
        project.path().join("notes").display().to_string()
    );
    assert!(!private.path().join("notes").exists());
}

#[test]
fn unknown_arguments_are_refused_instead_of_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let request = tool(dir.path(), None);
    assert!(
        request
            .call(&json!({ "name": "notes", "path": "../elsewhere" }))
            .is_err()
    );
}
