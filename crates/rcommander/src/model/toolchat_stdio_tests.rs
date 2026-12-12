//! Isolated MCP peer. Only the fixture logs requests and replies with inert data.

use super::*;
use crate::model::CommandOutcome;
use rc_core::config::{McpServerConfig, Settings};
use rc_core::location::Location;
use serde_json::json;

const PEER: &str = r#"
while IFS= read -r line; do
    id=$(printf '%s' "$line" | sed -n 's/^{"id":\([0-9][0-9]*\).*/\1/p')
    case "$line" in
        *'"method":"initialize"'*)
            printf 'initialize\n' >> "$2"
            printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}}\n' "$id"
            ;;
        *'"method":"tools/list"'*)
            printf 'tools/list\n' >> "$2"
            cat "$1"
            ;;
        *'"method":"tools/call"'*)
            printf 'tools/call\n' >> "$2"
            printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"ok"}]}}\n' "$id"
            ;;
        *'"method":"resources/list"'*|*'"method":"prompts/list"'*)
            printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"unsupported"}}\n' "$id"
            ;;
        *'"method":"exit"'*) exit 0 ;;
    esac
done
"#;

fn definition() -> Value {
    json!({
        "name": "read_note",
        "description": "Read one note",
        "annotations": {"readOnlyHint": true},
        "inputSchema": {
            "type": "object",
            "properties": {"id": {"type": "integer"}},
            "required": ["id"],
            "additionalProperties": false
        }
    })
}

pub(in crate::model) struct Peer {
    dir: tempfile::TempDir,
}

impl Peer {
    pub(in crate::model) fn start() -> (Self, Model) {
        Self::start_with(vec![definition()])
    }

    /// A peer publishing exactly these tools, all trusted for reading.
    pub(in crate::model) fn start_with(definitions: Vec<Value>) -> (Self, Model) {
        let peer = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        let path = peer.dir.path();
        let entry = McpServerConfig {
            name: "notes".into(),
            transport: "stdio".into(),
            command: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                PEER.into(),
                "fixture".into(),
                path.join("tools.json").to_str().unwrap().into(),
                path.join("requests").to_str().unwrap().into(),
            ],
            ..Default::default()
        };
        let mut settings = Settings::default();
        settings.agent.clients.push(entry);
        let mut model = Model::for_test(settings, Location::local(path), Location::local(path));
        model.set_audit(rc_core::audit::AuditLog::new(path.join("audit.log"), true));
        let names: Vec<String> = definitions
            .iter()
            .filter_map(|tool| tool["name"].as_str().map(str::to_string))
            .collect();
        peer.publish(definitions);
        assert!(matches!(
            model.discover_mcp_server("notes"),
            CommandOutcome::Ok
        ));
        for name in names {
            if GatewayTool::from_name(&name).is_none() {
                model
                    .set_mcp_tool_trust("notes", &name, ToolTrust::Allow, "")
                    .unwrap();
            }
        }
        std::fs::write(path.join("requests"), "").unwrap();
        (peer, model)
    }

    fn write_response(&self, response: Value) {
        std::fs::write(self.dir.path().join("tools.json"), format!("{response}\n")).unwrap();
    }

    fn publish(&self, definitions: Vec<Value>) {
        self.write_response(json!({"jsonrpc":"2.0", "id":2, "result":{"tools":definitions}}));
    }

    pub(in crate::model) fn requests(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("requests"))
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

fn run(model: &mut Model, arguments: Value) -> Vec<rc_core::audit::Event> {
    run_with_answer(model, arguments, None)
}

fn run_with_answer(
    model: &mut Model,
    arguments: Value,
    approval: Option<ApprovalDecision>,
) -> Vec<rc_core::audit::Event> {
    let round = model.tool_round();
    let mut asked = false;
    let mut events = Vec::new();
    let _ = run_tool_loop(
        &round,
        &mut Vec::new(),
        &StreamControl::default(),
        &mut |event| match event {
            ChatEvent::ToolQuestion { reply, .. } => {
                if let Some(approval) = approval {
                    assert!(reply.send(approval, crate::model::policy::CONFIRM_WORD));
                }
            }
            event => events.push(event),
        },
        |_, _| {
            Ok(ChatReply {
                content: String::new(),
                model: "fixture".into(),
                done_reason: None,
                prompt_tokens: None,
                answer_tokens: None,
                reasoning: None,
                tool_calls: if std::mem::replace(&mut asked, true) {
                    Vec::new()
                } else {
                    vec![rc_llm::ToolCall::new("notes__read_note", arguments.clone())]
                },
            })
        },
    );
    for event in events {
        match event {
            ChatEvent::ToolDefinitionStale(offered) => {
                model.invalidate_mcp_tool_definition(&offered)
            }
            ChatEvent::ToolApprovalVerified {
                offered,
                confirmation,
            } => {
                model.remember_verified_chat_tool(&offered, &confirmation);
            }
            _ => {}
        }
    }
    model.drain_chat_audit();
    model
        .audit()
        .read()
        .into_iter()
        .filter(|event| {
            event.operation.starts_with("tool:") || event.operation.starts_with("tool-result:")
        })
        .collect()
}

fn assert_denied(events: &[rc_core::audit::Event]) {
    assert!(
        events
            .iter()
            .any(|event| event.operation == "tool:read_note" && event.verdict == Verdict::Denied),
        "{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| event.operation == "tool-result:read_note"),
        "{events:?}"
    );
}

#[test]
fn the_unchanged_approved_definition_is_sent_on_the_discovered_stdio_session() {
    let (peer, mut model) = Peer::start();
    let events = run(&mut model, json!({"id": 1}));
    assert_eq!(peer.requests(), ["initialize", "tools/list", "tools/call"]);
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].note, "transport-returned");
}

#[test]
fn craft_lookup_asks_for_each_app_on_the_same_gateway() {
    let tools = [
        (
            "craft_find_tools",
            json!({"app": {"type": "string"}, "query": {"type": "string"}}),
        ),
        (
            "craft_describe_tool",
            json!({"app": {"type": "string"}, "tool": {"type": "string"}}),
        ),
        (
            "craft_call_tool",
            json!({"app": {"type": "string"}, "tool": {"type": "string"}}),
        ),
    ];
    let (peer, mut model) = Peer::start_with(
        tools
            .into_iter()
            .map(|(name, properties)| {
                json!({
                    "name": name,
                    "inputSchema": {"type": "object", "properties": properties},
                    "annotations": {"readOnlyHint": true},
                })
            })
            .collect(),
    );
    model.policy = rc_core::policy::Policy::for_user_profile(None);
    // Simulate records written before RCommander knew these gateway operations could run code.
    let stored = &mut model.settings.agent.mcp_servers[0];
    stored.trust = rc_core::mcptools::TrustLevel::Trusted;
    for tool in &mut stored.tools {
        tool.trust = ToolTrust::Allow;
        tool.owner_answer = Some(ToolTrust::Allow);
        tool.danger = Danger::ReadOnly;
    }

    let round = model.tool_round();
    assert!(
        round
            .tools
            .iter()
            .all(|tool| tool.tool != "craft_call_tool")
    );
    let index = round.discovery.as_ref().unwrap();
    let lookup = index.describe("notes__craft_find_tools").unwrap();
    assert_eq!(lookup.danger, Danger::Mutating);
    assert_eq!(lookup.trust, ToolTrust::Ask);
    let unsafe_call = index.describe("notes__craft_call_tool").unwrap();
    assert!(index.bind(&unsafe_call.id, &unsafe_call.revision).is_err());

    let mut attempts = [
        rc_llm::ToolCall::new(
            "notes__craft_find_tools",
            json!({"app": "pdfcraft", "query": "OCR"}),
        ),
        rc_llm::ToolCall::new(
            "notes__craft_describe_tool",
            json!({"app": "gridcraft", "tool": "grid.info"}),
        ),
        rc_llm::ToolCall::new(
            "notes__craft_find_tools",
            json!({"app": "pdfcraft", "query": "OCR"}),
        ),
    ]
    .into_iter();
    let mut questions = Vec::new();
    run_tool_loop(
        &round,
        &mut Vec::new(),
        &StreamControl::default(),
        &mut |event| match event {
            ChatEvent::ToolQuestion {
                offered,
                arguments,
                question,
                origin,
                reply,
            } => {
                let approved_requests = ["initialize", "tools/list", "tools/call"];
                let expected: &[&str] = if questions.is_empty() {
                    &[]
                } else {
                    &approved_requests
                };
                assert_eq!(peer.requests(), expected);
                let decision = match questions.len() {
                    0 => ApprovalDecision::Once,
                    1 => ApprovalDecision::Denied,
                    _ => ApprovalDecision::Always,
                };
                questions.push(question.clone());
                if decision == ApprovalDecision::Once {
                    assert!(model.ask_tool_question(offered, arguments, question, origin, reply));
                    let Some(crate::model::Dialog::AgentApproval(dialog)) = model.top_dialog()
                    else {
                        panic!("expected the one-time approval dialog");
                    };
                    assert!(!dialog.allow_always);
                    assert_eq!(
                        dialog.pending.operation,
                        rc_core::policy::Operation::Execute
                    );
                    let id = dialog.chat_tool.unwrap();
                    assert!(model.answer_tool_question(id, decision, ""));
                    model.prune_tool_dialogs();
                } else {
                    assert!(reply.send(decision, crate::model::policy::CONFIRM_WORD));
                }
            }
            ChatEvent::ToolApprovalVerified { .. } => {
                panic!("a lookup cannot grant standing trust")
            }
            _ => {}
        },
        |_, _| {
            Ok(ChatReply {
                content: String::new(),
                model: "fixture".into(),
                done_reason: None,
                prompt_tokens: None,
                answer_tokens: None,
                reasoning: None,
                tool_calls: attempts.next().into_iter().collect(),
            })
        },
    )
    .expect("the tool loop reaches its final answer");
    assert_eq!(questions.len(), 3);
    assert!(questions[0].contains("pdfcraft"));
    assert!(questions[1].contains("gridcraft/grid.info"));
    assert!(questions[2].contains("pdfcraft"));
    assert_eq!(peer.requests(), ["initialize", "tools/list", "tools/call"]);
}

/// One note tool among `total`, so most of them cannot be offered.
fn many_notes(total: usize) -> Vec<Value> {
    (0..total)
        .map(|index| {
            let mut tool = definition();
            tool["name"] = json!(format!("read_note_{index:02}"));
            tool["description"] = json!(format!("Read note number {index}"));
            tool
        })
        .collect()
}

#[test]
fn a_tool_past_the_offer_limit_is_found_described_and_called_on_a_real_stdio_server() {
    let (peer, model) = Peer::start_with(many_notes(40));
    // The limit hides the last tools, and the pair that can find them is offered because of it.
    let offered: Vec<String> = model
        .chat_tools()
        .into_iter()
        .map(|tool| tool.offered_name)
        .collect();
    assert!(!offered.contains(&"notes__read_note_39".to_string()));
    assert!(offered.contains(&"rcommander_builtin__find_capabilities".to_string()));
    std::fs::write(peer.dir.path().join("requests"), "").unwrap();

    let round = model.tool_round();
    let mut events = Vec::new();
    let mut round_number = 0;
    let reply = run_tool_loop(
        &round,
        &mut Vec::new(),
        &StreamControl::default(),
        &mut |event| events.push(event),
        |_, tools: &[rc_llm::ToolSpec]| {
            round_number += 1;
            Ok(ChatReply {
                content: String::new(),
                model: "fixture".into(),
                done_reason: None,
                prompt_tokens: None,
                answer_tokens: None,
                reasoning: None,
                tool_calls: match round_number {
                    1 => vec![rc_llm::ToolCall::new(
                        "rcommander_builtin__find_capabilities",
                        json!({ "query": "read_note_39" }),
                    )],
                    2 => vec![rc_llm::ToolCall::new(
                        "rcommander_builtin__describe_capability",
                        json!({ "id": "notes__read_note_39" }),
                    )],
                    3 => {
                        // The definition is only callable because it was described: it is absent
                        // from the list the first round was given.
                        assert!(tools.iter().any(|spec| spec.name == "notes__read_note_39"));
                        vec![rc_llm::ToolCall::new(
                            "notes__read_note_39",
                            json!({ "id": 39 }),
                        )]
                    }
                    _ => Vec::new(),
                },
            })
        },
    )
    .expect("the answer completes");
    assert_eq!(reply.content, "");

    // The real peer saw the call, and the audit recorded the brokered result.
    let requests = peer.requests();
    assert_eq!(requests.last().map(String::as_str), Some("tools/call"));
    let notes: Vec<String> = events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Tool(note) => Some(note.summary()),
            _ => None,
        })
        .collect();
    assert!(
        notes.iter().any(|note| note.contains("read_note_39")),
        "{notes:?}"
    );
}

#[test]
fn removal_schema_change_annotations_and_duplicates_are_denied_before_tools_call() {
    let mut changed_schema = definition();
    changed_schema["inputSchema"]["properties"]["id"]["type"] = json!("string");
    let mut changed_annotations = definition();
    changed_annotations["annotations"]["readOnlyHint"] = json!(false);
    for definitions in [
        vec![],
        vec![changed_schema],
        vec![changed_annotations],
        vec![definition(), definition()],
    ] {
        let (peer, mut model) = Peer::start();
        peer.publish(definitions);
        let events = run(&mut model, json!({"id": 1}));
        assert_eq!(peer.requests(), ["initialize", "tools/list"]);
        assert_denied(&events);
    }
}

#[test]
fn changed_configuration_is_denied_before_connect() {
    let (peer, mut model) = Peer::start();
    model.settings.agent.clients[0]
        .args
        .push("different".into());
    let events = run(&mut model, json!({"id": 1}));
    assert!(peer.requests().is_empty());
    assert_denied(&events);
}

#[test]
fn rediscovery_forgets_an_approval_after_the_server_configuration_changes() {
    let (peer, mut model) = Peer::start();
    model.settings.agent.clients[0]
        .args
        .push("different".into());
    assert!(matches!(
        model.discover_mcp_server("notes"),
        CommandOutcome::Ok
    ));
    assert!(model.mcp_tool_asks("notes", "read_note"));
    assert!(!peer.requests().iter().any(|method| method == "tools/call"));
}

#[test]
fn a_permanent_answer_requires_the_same_live_definition() {
    for changed in [false, true] {
        let (peer, mut model) = Peer::start();
        model
            .set_mcp_tool_trust("notes", "read_note", ToolTrust::Ask, "")
            .unwrap();
        if changed {
            let mut tool = definition();
            tool["annotations"]["readOnlyHint"] = json!(false);
            peer.publish(vec![tool]);
        }
        let events = run_with_answer(&mut model, json!({"id": 1}), Some(ApprovalDecision::Always));
        assert_eq!(model.mcp_tool_allowed("notes", "read_note"), !changed);
        assert_eq!(
            peer.requests().contains(&"tools/call".to_string()),
            !changed
        );
        if changed {
            assert_denied(&events);
            assert!(
                model
                    .chat_tools()
                    .iter()
                    .all(|tool| tool.server == rc_runtime::native::BUILTIN_SERVER),
                "the configured server offers nothing after the owner refused it"
            );
        }
    }
}

#[test]
fn invalid_and_missing_arguments_never_reach_tools_call() {
    for arguments in [
        json!({"id":"wrong"}),
        json!({}),
        Value::Null,
        json!({"id":1,"extra":true}),
    ] {
        let (peer, mut model) = Peer::start();
        let events = run(&mut model, arguments);
        assert!(!peer.requests().iter().any(|method| method == "tools/call"));
        assert_denied(&events);
    }
}

#[test]
fn failed_live_discovery_never_reaches_tools_call() {
    let (peer, mut model) = Peer::start();
    peer.write_response(
        json!({"jsonrpc":"2.0","id":2,"error":{"code":-32601,"message":"fixture-error-payload"}}),
    );
    let events = run(&mut model, json!({"id": 1}));
    assert_eq!(peer.requests(), ["initialize", "tools/list"]);
    assert_denied(&events);
    assert!(
        !events
            .iter()
            .any(|event| event.note.contains("fixture-error-payload"))
    );
}

#[test]
fn validation_cannot_read_a_schema_reference_from_disk() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schema.json");
    std::fs::write(&path, r#"{"type":"object"}"#).unwrap();
    let definition = ToolDefinition {
        input_schema: json!({"$ref": format!("file://{}", path.display())}).to_string(),
        fingerprint: String::new(),
    };
    assert!(validate_mcp_arguments(&definition, &json!({})).is_err());
}
