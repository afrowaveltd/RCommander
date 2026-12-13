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
    model.settings.agent.model = "project-fixture".into();
    model.set_ai_provider(Some(std::sync::Arc::new(rc_llm::OllamaProvider::new(
        "http://127.0.0.1:11434",
    ))));
    model.set_audit(rc_core::audit::AuditLog::new(
        profile.join("audit.log"),
        true,
    ));
    model
}

fn grant_project(model: &mut Model) -> CommandOutcome {
    let outcome = model.request_developer_scope();
    if outcome == CommandOutcome::Ok {
        assert!(
            !model.has_developer_scope(),
            "the review must wait for the owner"
        );
        model.confirm_developer_scope()
    } else {
        outcome
    }
}

fn project_round(model: &Model) -> ToolRound {
    model.tool_round_for_binding(
        model
            .chat_session
            .project_pin
            .as_ref()
            .map(super::Pin::binding),
    )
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
            // A run's result is the data the model reads; a refusal is its own sentence.
            ChatEvent::Tool(crate::model::toolchat::ToolNote::Ran { label, text }) => {
                events.push(format!("{label}: {text}"))
            }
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
fn a_project_grant_is_private_and_never_ambient_policy() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let mut model = model_in(&root, dir.path());
    assert_eq!(grant_project(&mut model), CommandOutcome::Ok);
    assert!(
        model.chat_is_private(),
        "the project folder enters private history"
    );
    let scope = model.developer_scope().unwrap();
    assert!(
        model
            .policy
            .grants
            .iter()
            .all(|grant| grant.id != scope.grant.id)
    );
}

#[test]
fn a_provider_with_the_same_model_name_at_another_endpoint_has_no_project_access() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let mut model = model_in(&root, dir.path());
    assert_eq!(grant_project(&mut model), CommandOutcome::Ok);
    let scope = model.developer_scope().unwrap().clone();
    let approved = project_round(&model);
    assert!(
        approved
            .tools
            .iter()
            .any(|tool| tool.tool == "apply_project_patch")
    );
    assert!(
        approved
            .policy
            .grants
            .iter()
            .any(|grant| grant.id == scope.grant.id)
    );
    let replacement = rc_core::generation::GenerationBinding::new(
        None,
        "ollama",
        "http://127.0.0.1:11435",
        scope.binding.name(),
    )
    .unwrap();
    for round in [
        model.tool_round(),
        model.tool_round_for_binding(Some(&replacement)),
    ] {
        assert!(
            round
                .tools
                .iter()
                .all(|tool| tool.tool != "apply_project_patch")
        );
        assert!(
            round
                .policy
                .grants
                .iter()
                .all(|grant| grant.id != scope.grant.id)
        );
    }

    model.set_ai_provider(Some(std::sync::Arc::new(rc_llm::OllamaProvider::new(
        replacement.endpoint(),
    ))));
    model.chat().input = "Continue the project".into();
    assert!(matches!(
        model.chat_send_from(None),
        CommandOutcome::Failed(_)
    ));
    assert!(!model.chat_is_running());
    assert_eq!(model.chat().input, "Continue the project");
    assert!(!model.chat_markdown().contains(&root.display().to_string()));
    assert_eq!(model.revoke_developer_scope(), CommandOutcome::Ok);
    assert!(matches!(
        model.chat_send_from(None),
        CommandOutcome::Failed(_)
    ));
    assert_eq!(model.chat_clear(), CommandOutcome::Ok);
    assert!(!model.chat_is_private());
    assert_eq!(grant_project(&mut model), CommandOutcome::Ok);
    assert_eq!(model.developer_scope().unwrap().binding, replacement);
}

#[test]
fn switching_provider_during_review_requires_a_new_grant() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let mut model = model_in(&root, dir.path());
    assert_eq!(model.request_developer_scope(), CommandOutcome::Ok);
    model.set_ai_provider(Some(std::sync::Arc::new(rc_llm::OllamaProvider::new(
        "http://127.0.0.1:11435",
    ))));
    assert!(matches!(
        model.confirm_developer_scope(),
        CommandOutcome::Failed(_)
    ));
    assert!(!model.has_developer_scope());
    assert!(!model.chat_is_private());
}

#[test]
fn the_owner_grants_one_folder_and_the_grant_says_exactly_what_it_covers() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let mut model = model_in(&root, dir.path());
    assert!(!model.has_developer_scope());
    assert_eq!(grant_project(&mut model), CommandOutcome::Ok);
    assert!(model.has_developer_scope());

    let scope = model.developer_scope().expect("a scope");
    assert_eq!(scope.scope.roots(), std::slice::from_ref(&root));
    let grant = &scope.grant;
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
        grant_project(&mut model),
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

    grant_project(&mut model);
    let after: Vec<String> = project_round(&model)
        .tools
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
    let patch = project_round(&model)
        .tools
        .into_iter()
        .find(|tool| tool.tool == "apply_project_patch")
        .expect("offered");
    assert_eq!(patch.danger, Some(rc_core::mcptools::Danger::Mutating));
    assert!(!patch.reaches_network);

    let old_round = project_round(&model);
    assert_eq!(model.revoke_developer_scope(), CommandOutcome::Ok);
    assert!(!model.has_developer_scope());
    let after: Vec<String> = project_round(&model)
        .tools
        .into_iter()
        .map(|tool| tool.tool)
        .collect();
    assert!(!after.iter().any(|name| name == "apply_project_patch"));
    assert!(old_round.admit(&StreamControl::default()).is_err());
    assert!(matches!(
        model.revoke_developer_scope(),
        CommandOutcome::Failed(_)
    ));
}

#[test]
fn ending_the_task_withdraws_its_project_grant_and_invalidates_old_rounds() {
    type Ending = (&'static str, fn(&mut Model));
    let endings: [Ending; 5] = [
        ("clear chat", |model| {
            assert_eq!(model.chat_clear(), CommandOutcome::Ok);
        }),
        ("start a public conversation", |model| {
            assert_eq!(model.chat_make_public(), CommandOutcome::Ok);
        }),
        ("import a conversation", |model| {
            let transcript = model.config_dir().join("import.md");
            std::fs::write(&transcript, "## You\n\nAnother task\n").unwrap();
            assert_eq!(model.chat_import_markdown(&transcript), CommandOutcome::Ok);
        }),
        ("revoke agent grants", |model| {
            assert_eq!(model.revoke_agent_grants(), 1);
        }),
        ("refresh security policy", Model::refresh_policy),
    ];
    for (ending, end) in endings {
        let dir = tempfile::tempdir().unwrap();
        let root = project(dir.path());
        let mut model = model_in(&root, dir.path());
        assert_eq!(grant_project(&mut model), CommandOutcome::Ok);
        let old_round = project_round(&model);
        let grant_id = model.developer_scope().unwrap().grant.id.clone();

        end(&mut model);

        assert!(
            !model.has_developer_scope(),
            "{ending} left the tools active"
        );
        assert!(
            model
                .policy
                .grants
                .iter()
                .all(|grant| grant.id != grant_id || grant.revoked),
            "{ending} left the grant active"
        );
        assert!(
            model
                .chat_tools()
                .iter()
                .all(|tool| !tool.tool.ends_with("_project_patch")),
            "{ending} still offers the patch tool"
        );
        assert!(
            old_round.admit(&StreamControl::default()).is_err(),
            "{ending} still admits a call from an old round"
        );
        assert_eq!(grant_project(&mut model), CommandOutcome::Ok);
    }
}

#[test]
fn inside_the_granted_project_a_patch_needs_no_second_question() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let mut model = model_in(&root, dir.path());
    grant_project(&mut model);
    let mut round = project_round(&model);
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
    grant_project(&mut model);
    let mut round = project_round(&model);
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
    let round = project_round(&model);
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
    grant_project(&mut model);
    // The owner's own answer about the tool still wins over the project grant.
    let mut round = project_round(&model);
    let revision = read_revision(&round);
    round
        .tools
        .iter_mut()
        .find(|tool| tool.tool == "apply_project_patch")
        .unwrap()
        .trust = ToolTrust::Deny;
    let mut events = Vec::new();
    drive(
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
    .unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.contains("the owner refused the tool")),
        "{events:?}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("src/main.rs")).unwrap(),
        "fn main() {\n    let x = 1;\n}\n"
    );
}

#[cfg(unix)]
#[test]
fn running_a_project_command_is_its_own_effect_and_executes_project_code() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let mut model = model_in(&root, dir.path());
    // The default test profile is the sandbox, which offers no execution at all; the owner's own
    // profile is what makes a project command possible in the first place.
    model.policy.profile = rc_core::policy::Profile::User;
    grant_project(&mut model);
    // Reading and writing the folder does not grant execution: it is a separate decision, and the
    // owner makes it for this run. A real project gets its command list from its own manifests;
    // this fixture supplies a reviewed one, so the test needs no toolchain installed.
    assert!(!model.policy.is_approved_this_session(Operation::Execute));
    model.developer_commands = Some(vec![rc_core::developer::ProjectCommand {
        id: "fixture-test",
        program: "/bin/sh",
        args: &["-c", "printf 'ran' > ran.txt; printf 'all good'"],
        declared_by: "fixture",
    }]);

    let command = || {
        vec![
            reply(vec![ToolCall::new(
                "rcommander_builtin__run_project_command",
                json!({ "command": "fixture-test" }),
            )]),
            reply(Vec::new()),
        ]
    };
    let mut unapproved = project_round(&model);
    unapproved.approval_timeout = std::time::Duration::from_millis(10);
    let mut questions = Vec::new();
    drive(&unapproved, command(), &mut questions).unwrap();
    assert!(
        questions.iter().any(|event| event == "question"),
        "{questions:?}"
    );
    assert!(!root.join("ran.txt").exists());
    model.policy.approve_for_session(Operation::Execute);
    let mut round = project_round(&model);
    round.approval_timeout = std::time::Duration::from_millis(50);
    let runner = round
        .tools
        .iter()
        .find(|tool| tool.tool == rc_runtime::native::PROJECT_RUN_TOOL)
        .expect("a declared command means the runner is offered");
    assert_eq!(runner.danger, Some(rc_core::mcptools::Danger::Destructive));
    assert!(!runner.reaches_network);

    let mut events = Vec::new();
    let reply = drive(&round, command(), &mut events).expect("the answer completes");
    assert!(reply.tool_calls.is_empty());
    assert!(
        !events.iter().any(|event| event == "question"),
        "an approved execution asked again: {events:?}"
    );
    // The project's own code ran, at the project root: its file is there and its output came back.
    let listing: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(
        std::fs::read_to_string(root.join("ran.txt")).unwrap(),
        "ran",
        "{events:?} listing={listing:?}"
    );
    assert!(
        events.iter().any(|event| event.contains("all good")),
        "{events:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_sandbox_profile_cannot_run_a_project_command_at_all() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    std::fs::write(root.join("Makefile"), "test:\n\t@printf 'ran' > ran.txt\n").unwrap();
    let mut model = model_in(&root, dir.path());
    // The default test profile is the sandbox: it shares a folder and offers no execution.
    assert_eq!(model.policy.profile, rc_core::policy::Profile::Sandbox);
    grant_project(&mut model);
    let mut round = project_round(&model);
    round.approval_timeout = std::time::Duration::from_millis(50);
    let mut events = Vec::new();
    drive(
        &round,
        vec![
            reply(vec![ToolCall::new(
                "rcommander_builtin__run_project_command",
                json!({ "command": "make-test" }),
            )]),
            reply(Vec::new()),
        ],
        &mut events,
    )
    .expect("the answer completes");
    // Refused before anything ran: the profile is the ceiling, and a project grant is not a way
    // around it.
    assert!(!root.join("ran.txt").exists(), "{events:?}");
    assert!(
        events
            .iter()
            .any(|event| event.contains("does not offer") || event.contains("not run")),
        "{events:?}"
    );
}

#[test]
fn a_denied_path_inside_a_granted_project_never_reaches_the_model() {
    use rc_runtime::ToolTransport;
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    std::fs::create_dir_all(root.join("secrets")).unwrap();
    std::fs::write(root.join("secrets").join("key.txt"), "SUPER-SECRET-VALUE\n").unwrap();
    let mut model = model_in(&root, dir.path());
    // The deny list first: refreshing the policy ends any project grant, so granting before it
    // would test a project that was revoked before it started.
    model
        .settings
        .agent
        .deny_paths
        .push(root.join("secrets").to_string_lossy().into_owned());
    model.refresh_policy();
    assert_eq!(grant_project(&mut model), CommandOutcome::Ok);
    assert!(
        model
            .policy
            .deny_paths
            .iter()
            .any(|path| path.ends_with("secrets")),
        "the deny list is in the policy the round is built from: {:?}",
        model.policy.deny_paths
    );

    let round = project_round(&model);
    let answer = round
        .transport
        .call(
            rc_runtime::native::BUILTIN_SERVER,
            "find_project_files",
            &serde_json::json!({ "pattern": "" }),
        )
        .expect("the tool answered");
    let paths: Vec<&str> = answer["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    assert!(paths.contains(&"README.md"), "{paths:?}");
    assert!(
        !paths.iter().any(|path| path.starts_with("secrets")),
        "the owner's deny list reached the walk: {paths:?}"
    );
    assert_eq!(answer["denied"], 1);

    // The same answer for the search, and the secret text is nowhere in it.
    let searched = round
        .transport
        .call(
            rc_runtime::native::BUILTIN_SERVER,
            "search_project",
            &serde_json::json!({ "query": "SUPER-SECRET-VALUE" }),
        )
        .expect("the tool answered");
    assert_eq!(searched["hits"], serde_json::json!([]));
    assert_eq!(searched["denied"], 1);
    assert!(!searched.to_string().contains("secrets"), "{searched}");
}
