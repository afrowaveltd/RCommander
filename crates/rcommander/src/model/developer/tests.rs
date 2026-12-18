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

/// A model whose explicitly selected chat binding is a hosted (remote) provider.
///
/// The endpoint is never dialled by these tests: the review and the send gate are decided before a
/// provider is called.
fn remote_model_in(root: &std::path::Path, profile: &std::path::Path) -> Model {
    remote_model_at(root, profile, "https://cloud.example.test")
}

fn remote_model_at(root: &std::path::Path, profile: &std::path::Path, base_url: &str) -> Model {
    use rc_core::ai_configuration::ChatPreference;
    use rc_core::model_catalog::{ModelCatalog, ModelProfile};
    use rc_core::providers::{ProviderConnection, ProviderKind};

    let mut model = model_in(root, profile);
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    model.strings = Box::new(crate::i18n::TranslatorStrings::discover(&locale_dir, "en"));
    let connection = ProviderConnection {
        id: "cloud".into(),
        kind: ProviderKind::OllamaCloud,
        base_url: base_url.into(),
        ..ProviderConnection::default()
    };
    let entry = ModelProfile {
        id: "cloud-model".into(),
        connection_id: "cloud".into(),
        model_id: "remote-chat".into(),
        enabled: true,
        capabilities: [rc_core::model_catalog::Capability::Text].into(),
        ..ModelProfile::default()
    };
    model.settings.agent.model_catalog = ModelCatalog {
        connections: vec![connection],
        models: vec![entry],
        ..ModelCatalog::default()
    };
    let resolved =
        rc_core::providers::resolve(&model.effective_catalogue(), "cloud-model").unwrap();
    model.settings.agent.remote_chat_model = Some(ChatPreference::Manual {
        id: "cloud-model".into(),
        binding: rc_core::generation::GenerationBinding::routed(&resolved),
        fallback: false,
    });
    model.chat_session.remote_model_selected = true;
    model.settings.agent.allow_remote_models = true;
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
    // The scope stores canonical roots; compare against the same canonical form.
    let root = project(dir.path()).canonicalize().unwrap();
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
fn a_project_example_never_writes_and_a_real_create_survives_a_failed_follow_up() {
    use crate::model::toolchat::run_tool_loop;
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let mut model = model_in(&root, dir.path());
    assert_eq!(grant_project(&mut model), CommandOutcome::Ok);
    let mut round = project_round(&model);
    round.approval_timeout = std::time::Duration::from_millis(50);
    let path = root.join("Hello.ps1");
    let content = "Write-Output 'Ahoj'\n";
    let name = "rcommander_builtin__create_project_text_file";
    let mut events = Vec::new();
    let mut example = reply(Vec::new());
    example.content = format!("```powershell\n{content}```");
    drive(&round, vec![example], &mut events).unwrap();
    assert!(events.is_empty());
    assert!(!path.exists());

    let mut calls = 0;
    let mut receipts = Vec::new();
    let result = run_tool_loop(
        &round,
        &mut vec![rc_llm::Message::user("Create Hello.ps1")],
        &StreamControl::default(),
        &mut |event| {
            if let ChatEvent::Tool(note) = event {
                receipts.extend(note.created_file());
            }
        },
        |_, tools| {
            calls += 1;
            if calls > 1 {
                return Err(RoundError::Message("fixture disconnected".into()));
            }
            let create = tools.iter().find(|spec| spec.name == name).unwrap();
            assert!(create.description.contains("before replying"));
            Ok(reply(vec![ToolCall::new(
                name,
                json!({ "path": "Hello.ps1", "content": content }),
            )]))
        },
    );
    assert!(matches!(result, Err(RoundError::Message(_))));
    assert_eq!(calls, 2);
    assert_eq!(receipts, [("Hello.ps1".to_string(), content.len() as u64)]);
    assert_eq!(std::fs::read_to_string(path).unwrap(), content);
}

#[test]
fn a_created_workspace_can_write_and_read_hello_without_another_question() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let profile = tempfile::tempdir().unwrap();
    let target = dir.path().join("notes");
    let mut model = model_in(&root, profile.path());
    model.chat_session.workspace_offer = Some(workspace_offer(&target));
    assert_eq!(model.chat_review_workspace_offer(), CommandOutcome::Ok);
    assert_eq!(model.confirm_developer_scope(), CommandOutcome::Ok);
    let mut round = project_round(&model);
    round.approval_timeout = std::time::Duration::from_millis(50);
    let mut events = Vec::new();

    drive(
        &round,
        vec![
            reply(vec![ToolCall::new(
                "rcommander_builtin__create_project_text_file",
                json!({ "path": "hello.txt", "content": "hello workspace\n" }),
            )]),
            reply(vec![ToolCall::new(
                "rcommander_builtin__read_project_lines",
                json!({ "path": "hello.txt", "first_line": 1, "lines": 3 }),
            )]),
            reply(Vec::new()),
        ],
        &mut events,
    )
    .expect("the answer completes");

    assert!(
        !events.iter().any(|event| event == "question"),
        "a create inside the approved workspace asked again: {events:?}"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("hello.txt")).unwrap(),
        "hello workspace\n"
    );
}

#[test]
fn a_created_workspace_can_make_a_folder_and_write_inside_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let profile = tempfile::tempdir().unwrap();
    let target = dir.path().join("notes");
    let mut model = model_in(&root, profile.path());
    model.chat_session.workspace_offer = Some(workspace_offer(&target));
    assert_eq!(model.chat_review_workspace_offer(), CommandOutcome::Ok);
    assert_eq!(model.confirm_developer_scope(), CommandOutcome::Ok);
    let mut round = project_round(&model);
    round.approval_timeout = std::time::Duration::from_millis(50);
    let mut events = Vec::new();

    drive(
        &round,
        vec![
            reply(vec![ToolCall::new(
                "rcommander_builtin__create_project_directory",
                json!({ "path": "scripts" }),
            )]),
            reply(vec![ToolCall::new(
                "rcommander_builtin__create_project_text_file",
                json!({ "path": "scripts/hello.txt", "content": "hello nested\n" }),
            )]),
            reply(vec![ToolCall::new(
                "rcommander_builtin__list_project_directory",
                json!({ "path": "scripts" }),
            )]),
            reply(Vec::new()),
        ],
        &mut events,
    )
    .expect("the answer completes");

    assert!(
        !events.iter().any(|event| event == "question"),
        "covered work asked again: {events:?}"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("scripts/hello.txt")).unwrap(),
        "hello nested\n"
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

#[test]
fn a_remote_project_review_names_the_destination_and_creates_the_reviewed_run() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let mut model = remote_model_in(&root, dir.path());

    assert_eq!(model.request_developer_scope(), CommandOutcome::Ok);
    let Some(crate::model::Dialog::DeveloperScopeReview(review)) = model.top_dialog() else {
        panic!("the remote folder must open the same review, not refuse it");
    };
    assert!(
        review.remote(),
        "the review must state that inference is remote"
    );
    assert_eq!(review.folder(), root.canonicalize().unwrap());
    assert!(
        model.chat_session.project_remote.is_none(),
        "nothing is approved before the owner answers"
    );

    assert_eq!(model.confirm_developer_scope(), CommandOutcome::Ok);
    assert!(model.has_developer_scope());
    let run = model
        .chat_session
        .project_remote
        .as_ref()
        .expect("yes approves this destination for this project");
    let project = run.project.as_ref().expect("a project-scoped run");
    assert_eq!(project.root, root.canonicalize().unwrap());
    assert_eq!(run.target.connection.base_url, "https://cloud.example.test");
    assert_eq!(run.target.model, "remote-chat");
    assert!(
        run.target
            .resolved
            .as_ref()
            .is_some_and(|resolved| !resolved.local),
        "the approved target is the hosted binding the dialog named"
    );
}

#[test]
fn declining_a_remote_project_review_grants_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let mut model = remote_model_in(&root, dir.path());

    assert_eq!(model.request_developer_scope(), CommandOutcome::Ok);
    model.close_top_dialog();
    assert!(!model.has_developer_scope());
    assert!(model.chat_session.project_pin.is_none());
    assert!(model.chat_session.project_remote.is_none());
}

#[test]
fn a_remote_project_turn_without_its_review_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let mut model = remote_model_in(&root, dir.path());
    assert_eq!(model.request_developer_scope(), CommandOutcome::Ok);
    assert_eq!(model.confirm_developer_scope(), CommandOutcome::Ok);
    // The folder grant survives, but the reviewed destination is gone: nothing may be sent.
    model.chat_session.project_remote = None;
    model.chat_session.input = "work in this folder".into();

    let outcome = model.chat_send();
    assert!(
        matches!(outcome, CommandOutcome::Failed(ref message) if message.contains("remote review is no longer current")),
        "a missing disclosure review must refuse rather than send: {outcome:?}"
    );
    assert!(!model.chat_is_running(), "no worker was started");
    assert!(model.chat_session.project_pin.is_some(), "the task is kept");
}

#[test]
fn a_changed_remote_destination_invalidates_the_project_review() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let mut model = remote_model_in(&root, dir.path());
    assert_eq!(model.request_developer_scope(), CommandOutcome::Ok);
    assert_eq!(model.confirm_developer_scope(), CommandOutcome::Ok);
    // Moving the endpoint after the review is a different destination, even with the same model.
    model.settings.agent.model_catalog.connections[0].base_url =
        "https://other.example.test".into();
    model.chat_session.input = "work in this folder".into();

    let outcome = model.chat_send();
    assert!(
        matches!(outcome, CommandOutcome::Failed(ref message) if message.contains("remote review is no longer current")),
        "the old approval cannot cover a moved destination: {outcome:?}"
    );
    assert!(!model.chat_is_running());
    assert!(
        model.chat_session.project_remote.is_none(),
        "the stale approval is revoked"
    );
}

#[test]
fn a_remote_project_turn_starts_with_its_reviewed_destination() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    // A closed loopback port: the reviewed backend is reached, fails fast and never leaves the
    // machine. The assertion is about the gate, not about a provider answer.
    let mut model = remote_model_at(&root, dir.path(), "http://127.0.0.1:9");
    assert_eq!(model.request_developer_scope(), CommandOutcome::Ok);
    assert_eq!(model.confirm_developer_scope(), CommandOutcome::Ok);
    model.chat_session.input = "work in this folder".into();

    assert_eq!(
        model.chat_send(),
        CommandOutcome::Ok,
        "the reviewed project run is the disclosure approval; it must not ask again"
    );
    assert!(model.chat_is_running(), "the project turn started");
    assert!(
        model.chat_remote_review().is_none(),
        "the project review already approved this destination; no second disclosure prompt"
    );
    assert!(
        model.chat_session.project_remote.is_some(),
        "the reviewed run carried the turn"
    );
    let questions = model
        .chat_session
        .lines
        .iter()
        .filter(|line| line.speaker == crate::model::chat::Speaker::User)
        .count();
    assert_eq!(questions, 1);
    model.chat_stop();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while model.chat_is_running() && std::time::Instant::now() < deadline {
        model.poll_chat();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(!model.chat_is_running());
}

#[test]
fn remote_models_offered_nothing_when_remote_use_is_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let mut model = remote_model_at(&root, dir.path(), "https://cloud.example.test");
    model.settings.agent.allow_remote_models = false;

    let outcome = model.request_developer_scope();
    assert!(
        matches!(outcome, CommandOutcome::Failed(ref message) if message.contains("Remote model use is turned off")),
        "a disabled remote capability is not reviewed, it is refused: {outcome:?}"
    );
    assert!(model.top_dialog().is_none());
    assert!(!model.has_developer_scope());
}

#[test]
fn turning_remote_models_off_refuses_the_granted_project_turn() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let mut model = remote_model_at(&root, dir.path(), "https://cloud.example.test");
    assert_eq!(model.request_developer_scope(), CommandOutcome::Ok);
    assert_eq!(model.confirm_developer_scope(), CommandOutcome::Ok);
    model.settings.agent.allow_remote_models = false;
    model.chat_session.input = "work in this folder".into();

    let outcome = model.chat_send();
    assert!(
        matches!(outcome, CommandOutcome::Failed(ref message) if message.contains("Remote model use is turned off")),
        "the global off switch must outrank an earlier review: {outcome:?}"
    );
    assert!(!model.chat_is_running());
    assert!(model.chat_session.project_pin.is_some(), "the task is kept");
}

fn workspace_offer(path: &std::path::Path) -> crate::model::chat::WorkspaceOffer {
    crate::model::chat::WorkspaceOffer {
        name: path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string(),
        parent: path.parent().unwrap().to_path_buf(),
        path: path.to_path_buf(),
        exists: path.exists(),
        parent_exists: path.parent().is_some_and(|parent| parent.is_dir()),
        inside_project: false,
    }
}

#[test]
fn a_workspace_offer_creates_nothing_until_the_owner_confirms() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let profile = tempfile::tempdir().unwrap();
    let target = dir.path().join("notes");
    let mut model = model_in(&root, profile.path());
    model.chat_session.workspace_offer = Some(workspace_offer(&target));

    assert_eq!(model.chat_review_workspace_offer(), CommandOutcome::Ok);
    assert!(model.top_dialog().is_some(), "the exact path is reviewed");
    assert!(!target.exists(), "reviewing must not create the folder");
    assert!(!model.has_developer_scope());

    assert_eq!(model.confirm_developer_scope(), CommandOutcome::Ok);
    assert!(target.is_dir(), "the reviewed folder now exists");
    let state = model.developer_scope().expect("a workspace grant");
    assert_eq!(
        state.scope.roots(),
        &[target.canonicalize().unwrap()],
        "the task root is the canonical new folder"
    );
    assert!(model.chat_workspace_offer().is_none(), "the offer is spent");
    assert!(
        !model.chat_session.workspace_continue,
        "no turn was waiting for this test's offer"
    );
}

#[test]
fn declining_a_workspace_offer_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let profile = tempfile::tempdir().unwrap();
    let target = dir.path().join("notes");
    let mut model = model_in(&root, profile.path());
    model.chat_session.workspace_offer = Some(workspace_offer(&target));
    model.chat_session.workspace_continue = true;

    model.chat_decline_workspace_offer();

    assert!(!target.exists());
    assert!(!model.has_developer_scope());
    assert!(model.chat_workspace_offer().is_none());
    assert!(!model.chat_session.workspace_continue);
}

#[test]
fn an_existing_folder_is_adopted_only_after_the_owner_reviews_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let profile = tempfile::tempdir().unwrap();
    let target = dir.path().join("notes");
    std::fs::create_dir(&target).unwrap();
    let mut model = model_in(&root, profile.path());
    model.chat_session.workspace_offer = Some(workspace_offer(&target));

    let outcome = model.chat_review_workspace_offer();

    assert_eq!(
        outcome,
        CommandOutcome::Ok,
        "the owner sees the exact folder"
    );
    assert!(!model.has_developer_scope(), "a review is not a grant");
    assert!(target.is_dir());
    assert_eq!(model.confirm_developer_scope(), CommandOutcome::Ok);
    assert!(model.has_developer_scope());
    let scope = model.developer_scope().unwrap();
    assert_eq!(scope.scope.roots()[0], target.canonicalize().unwrap());
    assert!(target.is_dir(), "the existing folder was not replaced");
}

#[test]
fn a_workspace_offer_that_names_a_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let profile = tempfile::tempdir().unwrap();
    let target = dir.path().join("notes");
    std::fs::write(&target, "not a folder").unwrap();
    let mut model = model_in(&root, profile.path());
    model.chat_session.workspace_offer = Some(workspace_offer(&target));

    let outcome = model.chat_review_workspace_offer();

    assert!(matches!(outcome, CommandOutcome::Failed(_)), "{outcome:?}");
    assert!(!model.has_developer_scope());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "not a folder");
}

#[cfg(unix)]
#[test]
fn a_workspace_cannot_be_created_through_a_symlinked_parent() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let profile = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(outside.path(), &link).unwrap();
    let target = link.join("notes");
    let mut model = model_in(&root, profile.path());
    model.chat_session.workspace_offer = Some(workspace_offer(&target));

    assert_eq!(model.chat_review_workspace_offer(), CommandOutcome::Ok);
    let outcome = model.confirm_developer_scope();

    assert!(
        matches!(outcome, CommandOutcome::Failed(_)),
        "a symlinked parent is refused, not followed: {outcome:?}"
    );
    assert!(!outside.path().join("notes").exists());
    assert!(!model.has_developer_scope());
}

#[test]
fn a_pinned_workspace_must_still_be_a_directory_at_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let profile = tempfile::tempdir().unwrap();
    let target = dir.path().join("notes");
    std::fs::create_dir(&target).unwrap();
    let mut model = model_in(&root, profile.path());
    model.chat_session.workspace_offer = Some(workspace_offer(&target));
    assert_eq!(model.chat_review_workspace_offer(), CommandOutcome::Ok);

    std::fs::rename(&target, dir.path().join("moved")).unwrap();
    std::fs::write(&target, "keep").unwrap();
    let outcome = model.confirm_developer_scope();
    assert!(matches!(outcome, CommandOutcome::Failed(_)), "{outcome:?}");
    assert!(!model.has_developer_scope());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
}

#[cfg(unix)]
#[test]
fn a_redirected_workspace_must_leave_the_unrelated_empty_directory_intact() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path());
    let profile = tempfile::tempdir().unwrap();
    let model = model_in(&root, profile.path());
    let expected = root.canonicalize().unwrap().join("notes");
    let other = dir.path().join("unrelated");
    std::fs::create_dir(&other).unwrap();
    std::os::unix::fs::symlink(&other, &expected).unwrap();

    assert!(model.verify_workspace_folder(&expected).is_err());
    assert!(other.is_dir());
    assert!(expected.is_symlink());
}
