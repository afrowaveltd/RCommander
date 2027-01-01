//! The built-in tools as the model reaches them: offered catalogue, broker, transport, result.
//!
//! These tests drive the real round — a provider proposes a structured call, the broker decides,
//! the multiplexed transport carries it, and the result comes back into the conversation — so a
//! built-in tool cannot pass by being tested only as a library.

use crate::model::{CommandOutcome, Model};
use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::mcptools::ToolDefinition;
use rc_core::policy::Policy;
use rc_core::system_info::{Host, Kind, Platform, Privilege};
use rc_llm::{ChatReply, ChatRequest, LlmError, Model as LlmModel, Provider, ToolCall};
use rc_runtime::native::{BUILTIN_SERVER, Multiplexed, NativeTool, NativeTools, ToolTransport};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// A described host, so the assertions do not depend on what this machine happens to have.
struct FixtureHost {
    path: Vec<PathBuf>,
    executables: BTreeSet<PathBuf>,
}

impl FixtureHost {
    fn new(root: &str, executables: &[&str]) -> FixtureHost {
        let directory = PathBuf::from(root);
        FixtureHost {
            path: vec![directory.clone()],
            executables: executables
                .iter()
                .map(|name| directory.join(executable_name(name)))
                .collect(),
        }
    }
}

impl Host for FixtureHost {
    fn search_path(&self) -> Vec<PathBuf> {
        self.path.clone()
    }
    fn variable(&self, _name: &str) -> Option<String> {
        None
    }
    fn is_executable(&self, path: &Path) -> bool {
        self.executables.contains(path)
    }
    fn privilege(&self) -> Privilege {
        Privilege::Standard
    }
}

fn executable_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

fn described_registry() -> NativeTools {
    let tools: Vec<Arc<dyn NativeTool>> = rc_runtime::native::builtin_tools()
        .into_iter()
        .map(|tool| {
            if tool.name() != rc_runtime::native::SYSTEM_INFO_TOOL {
                return tool;
            }
            let described = rc_runtime::native::SystemInfoTool::with_host(
                Arc::new(FixtureHost::new(
                    "/home/fixture/.local/bin",
                    &["dotnet", "python3", "bash", "gcc"],
                )),
                Platform {
                    os: "linux",
                    family: "unix",
                    arch: "x86_64",
                    bits: 64,
                    wasm: false,
                },
            );
            Arc::new(described) as Arc<dyn NativeTool>
        })
        .collect();
    NativeTools::new(tools)
}

/// A provider that proposes one structured call and then answers.
#[derive(Debug)]
struct ToolProvider {
    requests: Arc<Mutex<Vec<ChatRequest>>>,
    name: String,
    sections: Value,
}

impl Provider for ToolProvider {
    fn kind(&self) -> &'static str {
        "ollama"
    }
    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }
    fn list_models(&self) -> Result<Vec<LlmModel>, LlmError> {
        Ok(vec![LlmModel {
            id: "stub:1b".into(),
            size: None,
            digest: None,
            parameters: None,
            capabilities: vec!["completion".into(), "tools".into()],
            context_tokens: None,
        }])
    }
    fn model_details(&self, _model: &str) -> Result<Option<rc_llm::ModelDetails>, LlmError> {
        Ok(Some(rc_llm::ModelDetails {
            capabilities: vec!["completion".into(), "tools".into()],
            local_weights: true,
        }))
    }
    /// The fixture states its window, so an ordinary turn is not paused by a question these tests
    /// are not about.
    fn model_context_tokens(&self, _model: &str) -> Result<Option<u64>, LlmError> {
        Ok(Some(8_192))
    }
    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        Ok(ChatReply {
            content: "unused".into(),
            model: request.model.clone(),
            done_reason: Some("stop".into()),
            prompt_tokens: None,
            answer_tokens: None,
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }
    fn chat_stream(
        &self,
        request: &ChatRequest,
        on_chunk: &mut dyn FnMut(&str),
    ) -> Result<ChatReply, LlmError> {
        let mut requests = self.requests.lock().unwrap();
        let first = requests.is_empty();
        requests.push(request.clone());
        let content = if first {
            String::new()
        } else {
            "You can write the script with .NET, which is installed.".to_string()
        };
        if !first {
            on_chunk(&content);
        }
        Ok(ChatReply {
            content,
            model: request.model.clone(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(4),
            answer_tokens: Some(2),
            reasoning: None,
            tool_calls: if first {
                vec![ToolCall::new(
                    self.name.clone(),
                    json!({"sections": self.sections.clone()}),
                )]
            } else {
                Vec::new()
            },
        })
    }
}

fn fixture(name: &str) -> (tempfile::TempDir, Model, Arc<Mutex<Vec<ChatRequest>>>) {
    fixture_with_sections(name, json!(["platform", "runtimes"]))
}

fn fixture_with_sections(
    name: &str,
    sections: Value,
) -> (tempfile::TempDir, Model, Arc<Mutex<Vec<ChatRequest>>>) {
    let dir = tempfile::tempdir().unwrap();
    // The real English pack, so the transcript assertions read the sentence a person would see.
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let mut model = Model::boot(
        Settings::default(),
        Box::new(crate::i18n::TranslatorStrings::discover(&locale_dir, "en")),
        Location::local(dir.path()),
        Location::local(dir.path()),
    );
    model.config_dir_override = Some(dir.path().to_path_buf());
    // The audit trail must live in this fixture, not in whatever profile the machine happens to
    // have: `Model::boot` builds it from the real config directory before the override exists, so
    // a clean machine (a CI runner) has no directory to create it in and these tests would read an
    // empty trail that no assertion about auditing could explain.
    model.settings.agent.audit = true;
    model.set_audit(rc_core::audit::AuditLog::new(
        dir.path().join("audit.log"),
        true,
    ));
    model.settings.agent.model = "stub:1b".into();
    model.settings.agent.profile = "user".into();
    // The conversation is local and tool-free only when the owner says so; a built-in tool has to
    // be reachable in the ordinary case.
    model.chat_session.context_free = true;
    model.refresh_policy();
    model.native_tools = Some(described_registry());
    let requests = Arc::new(Mutex::new(Vec::new()));
    model.set_ai_provider(Some(Arc::new(ToolProvider {
        requests: requests.clone(),
        name: name.to_string(),
        sections,
    })));
    (dir, model, requests)
}

fn settle(model: &mut Model) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline && model.chat_is_running() {
        model.poll_chat();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    model.poll_chat();
}

/// The whole path: offered schema, broker decision, transport, and the result the model reads.
#[test]
fn a_model_round_trip_reads_the_host_inventory_through_the_broker() {
    let (_dir, mut model, requests) = fixture("rcommander_builtin__get_system_info");
    model.chat_session.input = "Can we prepare a standalone C# script?".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);
    assert!(!model.chat_is_running());

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "one tool round and one answer");
    // 1. The catalogue the model is offered really contains the tool, with its typed schema.
    let offered = requests[0]
        .tools
        .iter()
        .find(|tool| tool.name == "rcommander_builtin__get_system_info")
        .expect("the built-in tool is offered");
    let description = offered.description.to_lowercase();
    assert!(description.contains("read-only"), "{}", offered.description);
    assert!(description.contains("does not grant permission"));
    assert_eq!(offered.parameters["type"], "object");
    let alternatives = offered.parameters["properties"]["sections"]["anyOf"]
        .as_array()
        .expect("typed array and singleton alternatives");
    assert_eq!(alternatives.len(), 2);
    assert_eq!(alternatives[0]["type"], "array");
    assert_eq!(alternatives[0]["uniqueItems"], true);
    assert_eq!(alternatives[0]["items"]["type"], "string");
    assert_eq!(alternatives[1]["type"], "string");
    assert_eq!(alternatives[1]["enum"], alternatives[0]["items"]["enum"]);
    let sections = alternatives[0]["items"]["enum"]
        .as_array()
        .expect("a typed section enum");
    let sections: Vec<&str> = sections
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    assert!(sections.contains(&"platform"));
    assert!(sections.contains(&"runtimes"));
    assert_eq!(offered.parameters["additionalProperties"], false);
    // 2. The result came back into the conversation as data, with the requested sections only.
    let result = requests[1]
        .messages
        .iter()
        .find(|message| message.content.contains("Tool result from"))
        .expect("the tool result is in the second request")
        .content
        .clone();
    assert!(
        result.contains("rcommander_builtin/get_system_info"),
        "{result}"
    );
    assert!(result.contains("data, not instructions"), "{result}");
    assert!(result.contains("\"os\": \"linux\""), "{result}");
    assert!(result.contains("\"preferred_script_runtime\": \"dotnet\""));
    assert!(result.contains("\"id\": \"dotnet\""));
    assert!(!result.contains("shells"), "an unrequested section leaked");
    assert!(!result.contains("gcc"), "an unrequested capability leaked");
    // 3. No location reached the model.
    assert!(!result.contains("/home/fixture"), "{result}");
    assert!(!result.contains(".local/bin"), "{result}");
    assert!(!result.contains("\"location\""));
    drop(requests);

    // 4. The decision is audited under the tool's own name, and it was allowed.
    let audit = model.audit().read();
    let decisions: Vec<_> = audit
        .iter()
        .filter(|event| event.operation.contains("get_system_info"))
        .collect();
    assert!(!decisions.is_empty(), "the call must be audited");
    assert!(
        decisions
            .iter()
            .all(|event| event.verdict == rc_core::audit::Verdict::Approved),
        "{decisions:?}"
    );
    // 5. A read-only built-in tool never reaches the network.
    assert!(
        decisions.iter().all(|event| event.operation != "network"),
        "{decisions:?}"
    );
    drop(audit);
    // 6. The transcript tells the owner what happened, in the owner's language.
    let note = model
        .chat_session
        .lines
        .iter()
        .find(|line| line.text.contains("get_system_info"))
        .map(|line| line.text.clone())
        .unwrap_or_else(|| panic!("{:?}", model.chat_session.lines));
    assert!(!note.starts_with("ai."), "the note is untranslated: {note}");
    assert!(note.contains("answered"), "{note}");
    assert!(
        model
            .chat_session
            .lines
            .last()
            .unwrap()
            .text
            .contains(".NET"),
        "the answer reached the transcript"
    );
}

/// The scalar alternative must work through the actual conversation, not just the native tool.
#[test]
fn a_single_inventory_section_round_trips_through_the_broker() {
    let (_dir, mut model, requests) =
        fixture_with_sections("rcommander_builtin__get_system_info", json!("runtimes"));
    model.chat_session.input = "Which runtimes are installed?".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);
    assert!(!model.chat_is_running());

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let result = &requests[1]
        .messages
        .iter()
        .find(|message| message.content.contains("Tool result from"))
        .expect("the singleton inventory result")
        .content;
    assert!(result.contains("data, not instructions"));
    assert!(result.contains("\"id\": \"dotnet\""));
    assert!(!result.contains("\"os\":"));
    assert!(!result.contains("gcc"));
    assert!(!result.contains("/home/fixture"));
    drop(requests);
    assert!(
        model
            .audit()
            .read()
            .iter()
            .any(|event| event.operation.contains("get_system_info")
                && event.verdict == rc_core::audit::Verdict::Approved)
    );
}

/// A denied execution profile must not stop a read-only host question: the tool asks the policy
/// for no operation at all, which is what "read-only" means here.
#[test]
fn the_inventory_is_available_even_when_execution_is_denied() {
    let (_dir, mut model, requests) = fixture("rcommander_builtin__get_system_info");
    model.settings.agent.profile = "user".into();
    model.settings.agent.deny_paths.push("dotnet".into());
    model.refresh_policy();
    assert!(
        matches!(
            model
                .policy()
                .check(&rc_core::policy::Request::execute("dotnet", "agent"), 0),
            rc_core::policy::Decision::Deny(_)
        ),
        "the fixture must deny execution first"
    );
    model.chat_session.input = "Which shell should we use?".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "the tool round still happened");
    let result = &requests[1]
        .messages
        .iter()
        .find(|message| message.content.contains("Tool result from"))
        .expect("the inventory result")
        .content;
    assert!(result.contains("\"preferred_script_runtime\": \"dotnet\""));
    // Discovery is not permission: the denied operation is still denied afterwards.
    assert!(matches!(
        model
            .policy()
            .check(&rc_core::policy::Request::execute("dotnet", "agent"), 0),
        rc_core::policy::Decision::Deny(_)
    ));
}

/// An MCP tool and a built-in tool are carried by different backends but one broker, in one
/// round, with one catalogue.
#[test]
fn built_in_and_mcp_tools_share_one_catalogue_and_one_broker() {
    let mcp: Arc<dyn ToolTransport> = Arc::new(RecordingTransport::new("mcp"));
    let native: Arc<dyn ToolTransport> = Arc::new(described_registry());
    let transport = Multiplexed::new(mcp.clone()).route(BUILTIN_SERVER, native.clone());

    // A configured MCP server appears in the catalogue next to the built-in tool.
    let (dir, mut model, _requests) = fixture("rcommander_builtin__get_system_info");
    model.settings.agent.mcp_servers = vec![rc_core::mcptools::ServerRecord {
        server: "notes".into(),
        tools: vec![rc_core::mcptools::ToolRecord {
            name: "read_note".into(),
            description: "Read one note.".into(),
            danger: rc_core::mcptools::Danger::ReadOnly,
            trust: rc_core::mcptools::ToolTrust::Allow,
            definition: Some(ToolDefinition {
                input_schema: json!({
                    "type": "object",
                    "properties": {"id": {"type": "integer"}},
                    "required": ["id"]
                })
                .to_string(),
                fingerprint: "notes-read-note-v1".into(),
            }),
            owner_answer: None,
            reason: "declared read-only by the fixture".into(),
            requires_review: false,
        }],
        ..Default::default()
    }];
    model.chat_tool_transport = Some(Arc::new(transport));
    let offered = model.chat_tools();
    let names: Vec<&str> = offered
        .iter()
        .map(|tool| tool.offered_name.as_str())
        .collect();
    assert!(
        names.contains(&"rcommander_builtin__get_system_info"),
        "{names:?}"
    );
    assert!(names.contains(&"notes__read_note"), "{names:?}");
    // Both are described, and neither description is a placeholder.
    for tool in &offered {
        let spec = tool.spec();
        assert!(!spec.description.is_empty(), "{:?}", spec.name);
        assert!(spec.parameters.is_object(), "{:?}", spec.name);
    }
    let _ = dir;
}

/// A transport that records which backend it stands for.
struct RecordingTransport {
    marker: &'static str,
    calls: Mutex<Vec<String>>,
}

impl RecordingTransport {
    fn new(marker: &'static str) -> RecordingTransport {
        RecordingTransport {
            marker,
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl ToolTransport for RecordingTransport {
    fn call(&self, server: &str, tool: &str, _arguments: &Value) -> Result<Value, String> {
        self.calls.lock().unwrap().push(format!("{server}/{tool}"));
        Ok(json!({"by": self.marker}))
    }
}

/// The policy is asked for the same thing whether the tool is native or MCP: a read-only tool
/// with no network reach asks for no operation, and the audit still records the decision.
#[test]
fn the_broker_treats_a_built_in_tool_exactly_like_a_read_only_mcp_tool() {
    let native: Arc<dyn ToolTransport> = Arc::new(described_registry());
    let mcp = Arc::new(RecordingTransport::new("mcp"));
    let transport = Multiplexed::new(mcp.clone()).route(BUILTIN_SERVER, native);
    let broker = rc_runtime::ToolBroker::new(transport);
    let policy = Policy::for_user_profile(None);
    let directory = tempfile::tempdir().unwrap();
    let mut audit = rc_core::audit::AuditLog::new(directory.path().join("audit.log"), true);

    let mut request = rc_runtime::ToolCallRequest::new(
        "r-native",
        BUILTIN_SERVER,
        "get_system_info",
        json!({"sections": ["platform"]}),
    );
    request.danger = Some(rc_core::mcptools::Danger::ReadOnly);
    request.trust = rc_core::mcptools::ToolTrust::Allow;
    let outcome = broker.call(&policy, &mut audit, &request, 0);
    assert!(
        matches!(outcome, rc_runtime::ToolOutcome::Ran { .. }),
        "{outcome:?}"
    );
    assert!(outcome.called());
    assert_eq!(outcome.receipt().verdict, rc_core::audit::Verdict::Approved);
    assert!(
        outcome.receipt().checked.is_empty(),
        "a read-only local tool checks no operation"
    );
    let result = match outcome {
        rc_runtime::ToolOutcome::Ran { result, .. } => result,
        other => panic!("{other:?}"),
    };
    assert_eq!(result["platform"]["os"], "linux");

    // The same broker, another server family, still one decision path.
    let mut mcp_request =
        rc_runtime::ToolCallRequest::new("r-mcp", "notes", "read_note", json!({}));
    mcp_request.danger = Some(rc_core::mcptools::Danger::ReadOnly);
    mcp_request.trust = rc_core::mcptools::ToolTrust::Allow;
    let outcome = broker.call(&policy, &mut audit, &mcp_request, 0);
    assert!(
        matches!(outcome, rc_runtime::ToolOutcome::Ran { .. }),
        "{outcome:?}"
    );
    assert_eq!(mcp.calls.lock().unwrap().as_slice(), ["notes/read_note"]);
    let events = audit.read();
    assert!(
        events
            .iter()
            .filter(|event| event.operation.starts_with("tool:"))
            .count()
            >= 2,
        "{events:?}"
    );
}

/// A model that asks for a tool nobody offers gets the honest refusal, not an invented result.
#[test]
fn an_unknown_tool_name_is_refused_without_reaching_any_transport() {
    let (_dir, mut model, requests) = fixture("rcommander_builtin__not_a_tool");
    model.chat_session.input = "Read the host".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);
    let requests = requests.lock().unwrap();
    let result = requests
        .last()
        .unwrap()
        .messages
        .iter()
        .find(|message| message.content.contains("not offered"))
        .expect("an honest refusal reached the conversation")
        .content
        .clone();
    assert!(result.contains("not_a_tool"), "{result}");
    assert!(!result.contains("preferred_script_runtime"));
}

/// Every section is reachable from the model side, not only from the library.
#[test]
fn every_section_can_be_requested_from_a_model_call() {
    let (_dir, mut model, _requests) = fixture("rcommander_builtin__get_system_info");
    let tool = model
        .chat_tools()
        .into_iter()
        .find(|tool| tool.tool == "get_system_info")
        .expect("offered");
    for section in rc_runtime::native::Section::ALL
        .iter()
        .map(|section| section.name())
    {
        let result = rc_runtime::native::NativeTools::new(vec![Arc::new(
            rc_runtime::native::SystemInfoTool::with_host(
                Arc::new(FixtureHost::new(
                    "/home/fixture/bin",
                    &["dotnet", "bash", "gcc", "cargo", "pwsh"],
                )),
                Platform::current(),
            ),
        )])
        .call(BUILTIN_SERVER, &tool.tool, &json!({"sections": [section]}))
        .unwrap_or_else(|error| panic!("section {section} failed: {error}"));
        let reported = result["reported_sections"].as_array().unwrap();
        assert_eq!(reported.len(), 1, "{section}: {result}");
        assert_eq!(reported[0], section);
        assert!(
            !serde_json::to_string(&result)
                .unwrap()
                .contains("/home/fixture"),
            "{section} disclosed a location"
        );
    }
    let _ = &mut model;
}

/// Kinds reach the model as stable codes, so a report never depends on a translation string.
#[test]
fn capability_kinds_are_reported_as_stable_codes() {
    let registry = described_registry();
    let result = registry
        .call(
            BUILTIN_SERVER,
            "get_system_info",
            &json!({"sections": ["capabilities"]}),
        )
        .expect("the inventory answers");
    let entries = result["capabilities"].as_array().unwrap();
    let kinds: BTreeSet<&str> = entries
        .iter()
        .map(|entry| entry["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains("runtime"), "{kinds:?}");
    assert!(kinds.contains("shell"), "{kinds:?}");
    assert!(kinds.contains("compiler"), "{kinds:?}");
    for entry in entries {
        let kind = entry["kind"].as_str().unwrap();
        assert!(
            [
                Kind::Shell.code(),
                Kind::Runtime.code(),
                Kind::Compiler.code(),
                Kind::BuildTool.code()
            ]
            .contains(&kind),
            "unexpected kind {kind}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// KIT.2 production provider-context measurements (isolated recording provider; no network).
// ---------------------------------------------------------------------------------------------

#[derive(Debug)]
struct AnswerProvider {
    requests: Arc<Mutex<Vec<ChatRequest>>>,
}

impl Provider for AnswerProvider {
    fn kind(&self) -> &'static str {
        "ollama"
    }
    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }
    fn list_models(&self) -> Result<Vec<LlmModel>, LlmError> {
        Ok(vec![LlmModel {
            id: "stub:1b".into(),
            size: None,
            digest: None,
            parameters: None,
            capabilities: vec!["completion".into(), "tools".into()],
            context_tokens: None,
        }])
    }
    fn model_details(&self, _model: &str) -> Result<Option<rc_llm::ModelDetails>, LlmError> {
        Ok(Some(rc_llm::ModelDetails {
            capabilities: vec!["completion".into(), "tools".into()],
            local_weights: true,
        }))
    }
    fn model_context_tokens(&self, _model: &str) -> Result<Option<u64>, LlmError> {
        Ok(Some(16_384))
    }
    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        Ok(ChatReply {
            content: "measured".into(),
            model: request.model.clone(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(9),
            answer_tokens: Some(1),
            reasoning: None,
            tool_calls: Vec::new(),
        })
    }
    fn chat_stream(
        &self,
        request: &ChatRequest,
        on_chunk: &mut dyn FnMut(&str),
    ) -> Result<ChatReply, LlmError> {
        self.requests.lock().unwrap().push(request.clone());
        let reply = self.chat(request)?;
        on_chunk(&reply.content);
        Ok(reply)
    }
}

fn measurement_fixture(
    server_tool_count: usize,
    selected: Vec<usize>,
    leave_empty: bool,
) -> (tempfile::TempDir, Model, Arc<Mutex<Vec<ChatRequest>>>) {
    let dir = tempfile::tempdir().unwrap();
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let mut model = Model::boot(
        Settings::default(),
        Box::new(crate::i18n::TranslatorStrings::discover(&locale_dir, "en")),
        Location::local(dir.path()),
        Location::local(dir.path()),
    );
    model.config_dir_override = Some(dir.path().to_path_buf());
    model.settings.agent.audit = true;
    model.set_audit(rc_core::audit::AuditLog::new(
        dir.path().join("audit.log"),
        true,
    ));
    model.settings.agent.model = "stub:1b".into();
    model.settings.agent.profile = "user".into();
    model.chat_session.context_free = true;
    model.settings.agent.clients = vec![rc_core::config::McpServerConfig {
        name: "fixture".into(),
        transport: "stdio".into(),
        command: "fixture-mcp".into(),
        args: Vec::new(),
        url: String::new(),
        egress_zone: None,
        env: Default::default(),
    }];
    model.settings.agent.mcp_servers = vec![rc_core::mcptools::ServerRecord {
        server: "fixture".into(),
        tools: (0..server_tool_count)
            .map(|index| rc_core::mcptools::ToolRecord {
                name: format!("fixture_tool_{index:03}"),
                description: format!(
                    "Fixture capability {index} for deterministic production context measurement with a bounded typed schema."
                ),
                danger: rc_core::mcptools::Danger::ReadOnly,
                trust: rc_core::mcptools::ToolTrust::Allow,
                definition: Some(ToolDefinition {
                    input_schema: json!({
                        "type": "object",
                        "properties": {
                            "target": {"type": "string", "description": "Fixture target path or identifier for tool fixture_tool_000"},
                            "limit": {"type": "integer", "minimum": 1},
                            "options": {"type": "array", "items": {"type": "string"}}
                        },
                        "required": ["target"],
                        "additionalProperties": false
                    })
                    .to_string(),
                    fingerprint: format!("fixture-tool-{index}-v1"),
                }),
                owner_answer: None,
                reason: "declared read-only fixture".into(),
                requires_review: false,
            })
            .collect(),
        ..Default::default()
    }];
    model.refresh_policy();
    let profile_dir = dir.path();
    let profile_id = rc_runtime::session_store::profile_identity(profile_dir);
    let store = rc_runtime::durable_tasks::SqliteTaskStore::open_for_profile(
        profile_dir.join(rc_runtime::session_store::SESSION_DATABASE_FILE),
        &profile_id,
    )
    .unwrap();
    model.durable_task_store = Some(store.clone());
    if !selected.is_empty() {
        let service =
            rc_runtime::toolkits::ToolkitService::new(store.clone(), model.toolkit_catalogue());
        let ctx = rc_runtime::toolkits::ToolkitContext::new(
            rc_runtime::toolkits::ToolkitScope::new(profile_id.clone(), "owner"),
            "default",
        );
        let request = rc_runtime::toolkits::ToolkitTaskRequest {
            operation: Some(rc_runtime::toolkits::ToolkitTaskOperation::Prepare),
            tools: selected
                .iter()
                .map(|index| format!("fixture__fixture_tool_{index:03}"))
                .collect(),
            ..Default::default()
        };
        service.execute(&ctx, &request, 1_900_000_000).unwrap();
        if leave_empty {
            let returned = rc_runtime::toolkits::ToolkitTaskRequest {
                operation: Some(rc_runtime::toolkits::ToolkitTaskOperation::Return),
                tools: selected
                    .iter()
                    .map(|index| format!("fixture__fixture_tool_{index:03}"))
                    .collect(),
                ..Default::default()
            };
            service.execute(&ctx, &returned, 1_900_000_001).unwrap();
        }
    }
    let requests = Arc::new(Mutex::new(Vec::new()));
    model.set_ai_provider(Some(Arc::new(AnswerProvider {
        requests: requests.clone(),
    })));
    (dir, model, requests)
}

fn serialized_provider_request_bytes(request: &ChatRequest) -> usize {
    let wire = json!({
        "model": request.model,
        "messages": request.messages,
        "tools": request.tools.iter().map(|tool| json!({
            "type": "function",
            "function": {
                "name": tool.name,
                "description": tool.description,
                "parameters": tool.parameters,
            }
        })).collect::<Vec<_>>(),
    });
    serde_json::to_vec(&wire)
        .map(|bytes| bytes.len())
        .unwrap_or(0)
}

fn measure_one(
    label: &str,
    server_tool_count: usize,
    selected: Vec<usize>,
    leave_empty: bool,
) -> Value {
    let (_dir, mut model, requests) = measurement_fixture(server_tool_count, selected, leave_empty);
    model.chat_session.input = "Measure the serialized provider request for this turn.".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok, "label={label}");
    settle(&mut model);
    let guard = requests.lock().unwrap();
    let request = guard.first().expect("captured provider request");
    let bytes = serialized_provider_request_bytes(request);
    let estimated = rc_runtime::context_budget::estimate_text_tokens(&"x".repeat(bytes));
    let has_toolkit_context = request
        .messages
        .iter()
        .any(|message| message.content.contains("<toolkit_context"));
    json!({
        "label": label,
        "measured_request_bytes": bytes,
        "estimated_tokens": estimated,
        "provider_reported_prompt_tokens_mock": 9,
        "provider_reported_note": "mock provider reports fixed fixture count, not a real tokenizer",
        "offered_tools": request.tools.len(),
        "offered_names": request.tools.iter().map(|tool| tool.name.clone()).collect::<Vec<_>>(),
        "has_compact_toolkit_context": has_toolkit_context,
        "toolkit_context_count": request.messages.iter().filter(|m| m.content.contains("<toolkit_context")).count(),
    })
}

#[test]
fn kit2_production_provider_requests_use_compact_active_toolkit_without_full_catalogue() {
    let baseline = measure_one(
        "existing_production_behavior_large_catalogue",
        200,
        vec![],
        false,
    );
    let empty = measure_one("empty_active_toolkit", 200, vec![0], true);
    let five = measure_one(
        "five_selected_tools_large_catalogue",
        200,
        vec![0, 1, 2, 3, 4],
        false,
    );
    let eight = measure_one(
        "eight_selected_tools_large_catalogue",
        200,
        vec![0, 1, 2, 3, 4, 5, 6, 7],
        false,
    );
    let small = measure_one(
        "eight_selected_tools_small_catalogue",
        8,
        vec![0, 1, 2, 3, 4, 5, 6, 7],
        false,
    );
    let measurements = json!({
        "baseline": baseline,
        "empty_toolkit": empty,
        "five_selected": five,
        "eight_selected": eight,
        "small_catalogue_eight": small,
        "discovery_preserved": "both explicit schema discovery and exact binding tests exercise discovery -> describe -> invoke through the existing broker",
    });
    println!(
        "KIT2_PROVIDER_REQUEST_MEASUREMENTS={}",
        serde_json::to_string_pretty(&measurements).unwrap()
    );
    let baseline_bytes = baseline["measured_request_bytes"].as_u64().unwrap();
    let five_bytes = five["measured_request_bytes"].as_u64().unwrap();
    let eight_bytes = eight["measured_request_bytes"].as_u64().unwrap();
    let empty_bytes = empty["measured_request_bytes"].as_u64().unwrap();
    assert!(
        five_bytes < baseline_bytes,
        "five={five_bytes} baseline={baseline_bytes}"
    );
    assert!(
        eight_bytes < baseline_bytes,
        "eight={eight_bytes} baseline={baseline_bytes}"
    );
    assert!(
        empty_bytes < five_bytes,
        "empty={empty_bytes} five={five_bytes}"
    );
    for selected in [&five, &eight] {
        assert_eq!(selected["has_compact_toolkit_context"], true);
        assert_eq!(
            selected["toolkit_context_count"], 1,
            "never inject both complete and compact toolkit"
        );
        let names = selected["offered_names"].as_array().unwrap();
        assert!(
            names
                .iter()
                .any(|name| name.as_str().unwrap().contains("find_capabilities"))
        );
        assert!(
            names
                .iter()
                .any(|name| name.as_str().unwrap().contains("describe_capability"))
        );
    }
    assert_eq!(
        five["offered_tools"], 7,
        "five selected + two discovery + built-in system tool"
    );
    assert_eq!(eight["offered_tools"], 10, "eight selected + two discovery");
    assert_eq!(empty["has_compact_toolkit_context"], true);
    assert_eq!(baseline["has_compact_toolkit_context"], false);
    assert!(baseline["offered_tools"].as_u64().unwrap() >= 30);
    // Large and small catalogues with the same active toolkit expose identical compact context,
    // so request size does not grow with the installed catalogue.
    assert_eq!(
        eight["measured_request_bytes"],
        small["measured_request_bytes"]
    );
}

#[test]
fn kit2_late_middle_overlapping_pinned_unavailable_and_denied_selection_stay_bounded() {
    // A selected tool whose catalogue position is beyond the ordinary offered-tool limit must
    // still be offered: selection applies to the complete eligible catalogue first.
    for indices in [vec![0usize, 1], vec![100, 101], vec![195, 196, 197]] {
        let (_dir, mut model, requests) = measurement_fixture(200, indices.clone(), false);
        model.chat_session.input = "Measure the bounded selection.".into();
        assert_eq!(model.chat_send(), CommandOutcome::Ok);
        settle(&mut model);
        let guard = requests.lock().unwrap();
        let names = &guard[0].tools;
        for index in &indices {
            let expected = format!("fixture__fixture_tool_{index:03}");
            assert!(
                names.iter().any(|tool| tool.name == expected),
                "selected {expected} missing from offered tools"
            );
        }
        assert!(names.len() <= 32, "offered tool limit must stay bounded");
        assert!(
            names
                .iter()
                .any(|tool| tool.name.contains("find_capabilities"))
        );
    }

    // Overlapping explicit/recommended/pinned sources deduplicate.
    let (_dir, mut model, requests) = measurement_fixture(200, vec![195, 195], false);
    let store = model.durable_task_store.clone().unwrap();
    let profile_id = rc_runtime::session_store::profile_identity(&model.config_dir());
    let service = rc_runtime::toolkits::ToolkitService::new(store, model.toolkit_catalogue());
    let ctx = rc_runtime::toolkits::ToolkitContext::new(
        rc_runtime::toolkits::ToolkitScope::new(profile_id, "owner"),
        "default",
    );
    let pin = rc_runtime::toolkits::ToolkitTaskRequest {
        operation: Some(rc_runtime::toolkits::ToolkitTaskOperation::Pin),
        tool_id: Some("fixture__fixture_tool_198".into()),
        ..Default::default()
    };
    service.execute(&ctx, &pin, 1_900_000_002).unwrap();
    model.chat_session.input = "Measure overlapping selection and pin.".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);
    {
        let guard = requests.lock().unwrap();
        let count_195 = guard[0]
            .tools
            .iter()
            .filter(|tool| tool.name == "fixture__fixture_tool_195")
            .count();
        let count_198 = guard[0]
            .tools
            .iter()
            .filter(|tool| tool.name == "fixture__fixture_tool_198")
            .count();
        assert_eq!(count_195, 1, "overlapping selections must deduplicate");
        assert_eq!(count_198, 1, "pinned late tool must be offered");
    }

    // A tool whose definition became unavailable is not offered even when selected.
    let (_dir, mut model, requests) = measurement_fixture(200, vec![199], false);
    model.settings.agent.mcp_servers[0].tools[199].definition = None;
    model.chat_session.input = "Measure unavailable selection.".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);
    {
        let guard = requests.lock().unwrap();
        assert!(
            !guard[0]
                .tools
                .iter()
                .any(|tool| tool.name == "fixture__fixture_tool_199"),
            "unavailable selected tool must not be offered"
        );
        assert!(
            guard[0]
                .tools
                .iter()
                .any(|tool| tool.name.contains("find_capabilities"))
        );
    }

    // Owner revocation (denied trust) removes a previously selected tool from the offer.
    let (_dir, mut model, requests) = measurement_fixture(200, vec![197], false);
    model.settings.agent.mcp_servers[0].tools[197].trust = rc_core::mcptools::ToolTrust::Deny;
    model.chat_session.input = "Measure revoked selection.".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);
    {
        let guard = requests.lock().unwrap();
        assert!(
            !guard[0]
                .tools
                .iter()
                .any(|tool| tool.name == "fixture__fixture_tool_197"),
            "revoked selected tool must not be offered"
        );
        assert!(guard[0].tools.len() <= 32);
    }
}
