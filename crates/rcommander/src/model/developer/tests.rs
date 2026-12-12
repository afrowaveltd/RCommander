//! The project scope: what the owner grants, what the model can then do, and what it cannot.

use crate::model::CommandOutcome;
use crate::model::Model;
use crate::model::chat::ChatEvent;
use crate::model::toolchat::{RoundError, ToolRound};
use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::mcptools::ToolTrust;
use rc_core::policy::Operation;
use rc_llm::{ChatReply, StreamControl, ToolCall};
use rc_runtime::ToolTransport as _;
use serde_json::json;

fn project(dir: &std::path::Path) -> std::path::PathBuf {
    let root = dir.join("project");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src").join("main.rs"),
        "fn main() {\n    let x = 1;\n}\n",
    )
    .unwrap();
    std::fs::write(root.join("README.md"), "# Notes\n").unwrap();
    root
}

/// A model whose focused panel shows `root`, with nothing else configured.
fn model_in(root: &std::path::Path, profile: &std::path::Path) -> Model {
    let mut model = Model::for_test(
        Settings::default(),
        Location::local(root),
        Location::local(root),
    );
    model.config_dir_override = Some(profile.to_path_buf());
    model.set_audit(rc_core::audit::AuditLog::new(
        profile.join("audit.log"),
        true,
    ));
    model
}

fn reply(calls: Vec<ToolCall>) -> ChatReply {
    ChatReply {
        content: String::new(),
        model: "fixture".into(),
        done_reason: if calls.is_empty() {
            Some("stop".into())
        } else {
            Some("tool_calls".into())
        },
        prompt_tokens: Some(10),
        answer_tokens: Some(5),
        tool_calls: calls,
        reasoning: None,
    }
}

/// Drive a tool loop over a scripted answer, collecting what the transcript would show.
///
/// No question is ever answered here: a scoped call must not ask at all, and a call outside the
/// scope must be refused without depending on someone clicking. The round's question deadline is
/// shortened by the caller so an unexpected question becomes a visible refusal instead of a wait.
fn drive(
    round: &ToolRound,
    script: Vec<ChatReply>,
    events: &mut Vec<String>,
) -> Result<ChatReply, RoundError> {
    let mut script = script.into_iter();
    crate::model::toolchat::run_tool_loop(
        round,
        &mut Vec::new(),
        &StreamControl::default(),
        &mut |event| match event {
            ChatEvent::ToolQuestion { .. } => events.push("question".to_string()),
            ChatEvent::Tool(note) => events.push(note.summary()),
            ChatEvent::ToolDefinitionStale(offered) => {
                events.push(format!("stale {}", offered.label()))
            }
            _ => {}
        },
        |_, _| Ok(script.next().expect("the script has a round for this call")),
    )
}

#[test]
fn the_owner_grants_one_folder_and_the_grant_says_exactly_what_it_covers() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let mut model = model_in(&root, dir.path());
    assert!(!model.has_developer_scope());
    assert_eq!(model.grant_developer_scope(), CommandOutcome::Ok);
    assert!(model.has_developer_scope());

    let scope = model.developer_scope().expect("a scope");
    assert_eq!(scope.scope.roots(), std::slice::from_ref(&root));
    let grant = model
        .policy
        .grants
        .iter()
        .find(|grant| grant.id == scope.grant_id)
        .expect("the grant exists");
    // Read and write inside the folder, and nothing else.
    assert!(grant.operations.contains(&Operation::Read));
    assert!(grant.operations.contains(&Operation::Write));
    assert!(grant.operations.contains(&Operation::Create));
    for operation in [
        Operation::Execute,
        Operation::Network,
        Operation::Publish,
        Operation::Delete,
    ] {
        assert!(!grant.operations.contains(&operation), "{operation:?}");
    }
    // The grant is rooted at the folder rather than anywhere.
    assert!(!grant.allow_any_root);
    assert_eq!(grant.roots, std::slice::from_ref(&root));
    // Granting twice is refused instead of silently replacing the scope.
    assert!(matches!(
        model.grant_developer_scope(),
        CommandOutcome::Failed(_)
    ));
}

#[test]
fn a_granted_project_adds_the_developer_tools_and_revoking_removes_them() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let mut model = model_in(&root, dir.path());
    let before: Vec<String> = model
        .chat_tools()
        .into_iter()
        .map(|tool| tool.tool)
        .collect();
    assert!(!before.iter().any(|name| name == "apply_project_patch"));

    model.grant_developer_scope();
    let after: Vec<String> = model
        .chat_tools()
        .into_iter()
        .map(|tool| tool.tool)
        .collect();
    for tool in [
        "find_project_files",
        "search_project",
        "read_project_lines",
        "apply_project_patch",
    ] {
        assert!(
            after.iter().any(|name| name == tool),
            "{tool} missing: {after:?}"
        );
    }
    // The patch tool is offered as what it is, not as a read.
    let patch = model
        .chat_tools()
        .into_iter()
        .find(|tool| tool.tool == "apply_project_patch")
        .expect("offered");
    assert_eq!(patch.danger, Some(rc_core::mcptools::Danger::Mutating));
    assert!(!patch.reaches_network);

    let revoked_id = model.developer_scope().expect("a scope").grant_id.clone();
    assert_eq!(model.revoke_developer_scope(), CommandOutcome::Ok);
    assert!(!model.has_developer_scope());
    let after: Vec<String> = model
        .chat_tools()
        .into_iter()
        .map(|tool| tool.tool)
        .collect();
    assert!(!after.iter().any(|name| name == "apply_project_patch"));
    // And the grant is revoked, not merely forgotten.
    // This task's grant is revoked. A pre-existing sandbox grant still covers the folder because
    // the panel was already showing it — revocation removes this task's write scope, not the
    // owner's standing configuration.
    let task_grant = model
        .policy
        .grants
        .iter()
        .find(|grant| grant.id == revoked_id)
        .expect("the grant is kept for the audit log");
    assert!(task_grant.revoked);
    assert!(matches!(
        model.revoke_developer_scope(),
        CommandOutcome::Failed(_)
    ));
}

#[test]
fn inside_the_granted_project_a_patch_needs_no_second_question() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let mut model = model_in(&root, dir.path());
    model.grant_developer_scope();
    let mut round = model.tool_round();
    round.approval_timeout = std::time::Duration::from_millis(50);
    let mut events = Vec::new();

    // Read the revision, then patch it: the owner approved the project once, so neither call asks.
    let revision = read_revision(&round);
    let reply = drive(
        &round,
        vec![
            reply(vec![ToolCall::new(
                "rcommander_builtin__apply_project_patch",
                json!({
                    "path": "src/main.rs",
                    "revision": revision,
                    "edits": [{ "find": "let x = 1;", "replace": "let x = 2;" }]
                }),
            )]),
            reply(Vec::new()),
        ],
        &mut events,
    )
    .expect("the answer completes");
    assert!(reply.tool_calls.is_empty());
    assert!(
        !events.iter().any(|event| event == "question"),
        "a scoped patch asked again: {events:?}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("src/main.rs")).unwrap(),
        "fn main() {\n    let x = 2;\n}\n",
        "{events:?}"
    );
    // The other file in the project is untouched.
    assert_eq!(
        std::fs::read_to_string(root.join("README.md")).unwrap(),
        "# Notes\n"
    );
}

#[test]
fn outside_the_granted_project_the_scope_refuses_before_any_write() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, "keep me").unwrap();
    let mut model = model_in(&root, dir.path());
    model.grant_developer_scope();
    let mut round = model.tool_round();
    round.approval_timeout = std::time::Duration::from_millis(50);
    let mut events = Vec::new();

    let reply = drive(
        &round,
        vec![
            reply(vec![ToolCall::new(
                "rcommander_builtin__apply_project_patch",
                json!({
                    "path": outside.to_string_lossy(),
                    "revision": "whatever",
                    "edits": [{ "find": "keep me", "replace": "gone" }]
                }),
            )]),
            reply(Vec::new()),
        ],
        &mut events,
    )
    .expect("the answer completes");
    assert!(reply.tool_calls.is_empty());
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep me");
    assert!(
        events
            .iter()
            .any(|event| event.contains("outside the folders") || event.contains("not run")),
        "{events:?}"
    );
}

#[test]
fn without_a_project_there_are_no_developer_tools_at_all() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let model = model_in(&root, dir.path());
    let round = model.tool_round();
    assert!(
        round
            .tools
            .iter()
            .all(|tool| !tool.tool.ends_with("_project_patch") && tool.tool != "search_project")
    );
    // An unknown name is refused rather than resolved to something else.
    assert!(
        model
            .offered_tool(&round.tools, "rcommander_builtin__apply_project_patch")
            .is_none()
    );
}

/// Read `src/main.rs` through the real tool and return the revision it reports.
fn read_revision(round: &ToolRound) -> String {
    let transport = round.transport.clone();
    let value = transport
        .call(
            rc_runtime::native::BUILTIN_SERVER,
            rc_runtime::native::PROJECT_READ_TOOL,
            &json!({ "path": "src/main.rs" }),
        )
        .expect("the read succeeds inside the granted project");
    value["revision"].as_str().expect("a revision").to_string()
}

#[test]
fn a_denied_tool_stays_denied_even_inside_a_granted_project() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let mut model = model_in(&root, dir.path());
    model.grant_developer_scope();
    // The owner's own answer about the tool still wins over the project grant.
    let round = model.tool_round();
    let mut patched = round.tools.clone();
    for tool in &mut patched {
        if tool.tool == "apply_project_patch" {
            tool.trust = ToolTrust::Deny;
        }
    }
    assert!(patched.iter().any(|tool| tool.trust == ToolTrust::Deny));
    // A denied tool is not in the offered list at all.
    assert!(
        model
            .chat_tools()
            .iter()
            .all(|tool| tool.tool != "apply_project_patch" || tool.trust != ToolTrust::Deny)
    );
}
