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
            # One session answers several requests, so the reply carries the request's own id.
            sed "s/\"id\":\"ID\"/\"id\":$id/" "$1"
            ;;
        *'"method":"tools/call"'*)
            printf 'tools/call\n' >> "$2"
            printf '%s\n' "$line" >> "$3"
            case "$line" in
                *'"name":"craft_describe_tool"'*)
                    # A definition written for this very tool wins: a dispatcher and its command
                    # list are described in one answer, and each re-check must see its own.
                    requested=$(printf '%s' "$line" | sed -n 's/.*"tool":"\([^"]*\)".*/\1/p')
                    if [ -n "$requested" ] && [ -f "$7/$requested" ]; then
                        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":' "$id"
                        cat "$7/$requested"
                        printf '}]}}\n'
                        continue
                    fi
                    # Otherwise which definition to hand out is decided from a durable counter
                    # *before* the answer is written: the client may stop this fixture the moment it
                    # has read the response, so an advance afterwards would be a race. The last
                    # definition repeats once the queue is exhausted.
                    n=0
                    [ -f "$4.idx" ] && n=$(cat "$4.idx")
                    if [ -f "$4" ]; then
                        served=$(sed -n "$((n + 1))p" "$4")
                        if [ -n "$served" ]; then
                            printf '%s' "$served" > "$5"
                        fi
                        printf '%s' "$((n + 1))" > "$4.idx"
                    fi
                    printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":' "$id"
                    cat "$5"
                    printf '}]}}\n'
                    ;;
                *'"name":"craft_call_tool"'*)
                    # A nested tool the test gave an answer to (an app's own command list, for
                    # example) answers from its own file; the last `"tool"` in the line is the
                    # nested one, because the gateway's own arguments carry it.
                    nested=$(printf '%s' "$line" | sed -n 's/.*"tool":"\([^"]*\)".*/\1/p')
                    if [ -n "$nested" ] && [ -f "$6/$nested" ]; then
                        # A test can make the app go away mid-answer, which is what a crashed or
                        # restarted application looks like from here.
                        if [ "$(cat "$6/$nested")" = "__exit__" ]; then exit 1; fi
                        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":' "$id"
                        cat "$6/$nested"
                        printf '}]}}\n'
                    else
                        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"ok"}]}}\n' "$id"
                    fi
                    ;;
                *)
                    printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"ok"}]}}\n' "$id"
                    ;;
            esac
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
        let peer = Self::publishing(definitions);
        let path = peer.dir.path().to_path_buf();
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(&path),
            Location::local(&path),
        );
        model.set_audit(rc_core::audit::AuditLog::new(path.join("audit.log"), true));
        peer.attach(&mut model, "notes");
        // The discovery this fixture just performed is not part of what a test asserts about: the
        // log starts empty, exactly as before the peer could be attached by name.
        std::fs::write(path.join("requests"), "").unwrap();
        std::fs::write(path.join("calls"), "").unwrap();
        (peer, model)
    }

    /// A peer whose tools are published but which no model knows about yet.
    ///
    /// Useful for a test that needs two gateways in one model: the gateway's identity is only in
    /// the configured server name, so the same fixture can be attached twice under two names and
    /// each connection is its own peer.
    pub(in crate::model) fn publishing(definitions: Vec<Value>) -> Self {
        let peer = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        let path = peer.dir.path().to_path_buf();
        std::fs::write(path.join("requests"), "").unwrap();
        std::fs::write(path.join("calls"), "").unwrap();
        std::fs::create_dir_all(path.join("answers")).unwrap();
        std::fs::create_dir_all(path.join("described_by_tool")).unwrap();
        peer.publish(definitions);
        peer.describe(&json!({"name": "recognize", "inputSchema": {"type": "object"}}));
        peer
    }

    /// Configure this peer as the server `name` of `model`, discover it, and trust its own tools.
    pub(in crate::model) fn attach(&self, model: &mut Model, name: &str) {
        let path = self.dir.path();
        let entry = McpServerConfig {
            name: name.to_string(),
            transport: "stdio".into(),
            command: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                PEER.into(),
                "fixture".into(),
                path.join("tools.json").to_str().unwrap().into(),
                path.join("requests").to_str().unwrap().into(),
                path.join("calls").to_str().unwrap().into(),
                path.join("described").to_str().unwrap().into(),
                path.join("described.now").to_str().unwrap().into(),
                path.join("answers").to_str().unwrap().into(),
                path.join("described_by_tool").to_str().unwrap().into(),
            ],
            ..Default::default()
        };
        model.settings.agent.clients.push(entry);
        assert!(matches!(
            model.discover_mcp_server(name),
            CommandOutcome::Ok
        ));
        let names: Vec<String> = model
            .mcp_catalogue(name)
            .map(|catalogue| {
                catalogue
                    .tools
                    .iter()
                    .map(|tool| tool.name.clone())
                    .collect()
            })
            .unwrap_or_default();
        for tool in names {
            if GatewayTool::from_name(&tool).is_none() {
                model
                    .set_mcp_tool_trust(name, &tool, ToolTrust::Allow, "")
                    .unwrap();
            }
        }
    }

    /// Make the gateway describe exactly this app tool definition, as `craft_describe_tool` does.
    ///
    /// The definition is the app's own data: the fixture hands it over verbatim and the client
    /// decides what it means.
    pub(in crate::model) fn describe(&self, definition: &Value) {
        self.describe_sequence(std::slice::from_ref(definition));
    }

    /// Describe these definitions in order, one per `craft_describe_tool` call, repeating the last.
    pub(in crate::model) fn describe_sequence(&self, definitions: &[Value]) {
        let escaped = |definition: &Value| {
            serde_json::to_string(&definition.to_string()).expect("a JSON definition")
        };
        let path = self.dir.path();
        let (first, _) = definitions.split_first().expect("at least one definition");
        std::fs::write(path.join("described.now"), escaped(first)).unwrap();
        std::fs::write(
            path.join("described"),
            definitions
                .iter()
                .map(|definition| format!("{}\n", escaped(definition)))
                .collect::<String>(),
        )
        .unwrap();
        std::fs::write(path.join("described.idx"), "0").unwrap();
    }

    /// What `craft_describe_tool` answers for this exact app tool.
    pub(in crate::model) fn describe_tool(&self, tool: &str, definition: &Value) {
        let escaped = serde_json::to_string(&definition.to_string()).expect("a JSON definition");
        std::fs::write(
            self.dir.path().join("described_by_tool").join(tool),
            escaped,
        )
        .unwrap();
    }

    /// Make the app go away when this nested tool is called.
    pub(in crate::model) fn app_goes_away(&self, tool: &str) {
        std::fs::write(self.dir.path().join("answers").join(tool), "__exit__").unwrap();
    }

    /// What a nested tool answers, as the escaped JSON text the peer wraps in a content block.
    pub(in crate::model) fn answer(&self, tool: &str, value: &Value) {
        let escaped = serde_json::to_string(&value.to_string()).expect("a JSON answer");
        std::fs::write(self.dir.path().join("answers").join(tool), escaped).unwrap();
    }

    /// Every `tools/call` the peer received, in order, with the arguments it was sent.
    pub(in crate::model) fn calls(&self) -> Vec<(String, Value)> {
        std::fs::read_to_string(self.dir.path().join("calls"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let request: Value = serde_json::from_str(line).ok()?;
                let params = request.get("params")?;
                Some((
                    params.get("name")?.as_str()?.to_string(),
                    params.get("arguments").cloned().unwrap_or(Value::Null),
                ))
            })
            .collect()
    }

    /// The names of the tools the peer ran, in order.
    pub(in crate::model) fn called_tools(&self) -> Vec<String> {
        self.calls().into_iter().map(|(name, _)| name).collect()
    }

    /// Write the reply a `tools/list` gets, with a placeholder the peer fills with the request id.
    fn write_response(&self, response: Value) {
        let mut response = response;
        response["id"] = json!("ID");
        std::fs::write(self.dir.path().join("tools.json"), format!("{response}\n")).unwrap();
    }

    fn publish(&self, definitions: Vec<Value>) {
        self.write_response(json!({"jsonrpc": "2.0", "result": {"tools": definitions}}));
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
    // The dispatcher is offered now, because its own definition can be reviewed; what it may run
    // is still a per-call decision, and its standing answer is a question no profile can store
    // away. A stale saved allowance marks it as asking rather than as permitted.
    let dispatcher = round
        .tools
        .iter()
        .find(|tool| tool.tool == "craft_call_tool")
        .expect("the generic dispatcher is offered as a question");
    assert_eq!(dispatcher.trust, ToolTrust::Ask);
    let index = round.discovery.as_ref().unwrap();
    let lookup = index.describe("notes__craft_find_tools").unwrap();
    assert_eq!(lookup.danger, Danger::Mutating);
    assert_eq!(lookup.trust, ToolTrust::Ask);
    let described_call = index.describe("notes__craft_call_tool").unwrap();
    assert_eq!(described_call.danger, Danger::Destructive);
    assert_eq!(
        described_call.trust,
        ToolTrust::Ask,
        "binding a definition grants nothing: the broker still needs a reviewed app tool per call"
    );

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
        // The fourth lookup names the app the owner approved for the task with "always", so it
        // must not ask again — that is the reusable grant, on a real stdio peer.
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
                    // A lookup may now be allowed for the session — but only as the exact
                    // target it named, which the dialog says instead of promising a setting.
                    assert!(dialog.allow_always);
                    assert!(dialog.task_scope, "the answer is a target for this session");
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
    // Three questions for four lookups: "once" and "denied" are not remembered, and the app
    // approved for the task is still asked about when the *other* app is named in between.
    assert_eq!(questions.len(), 3);
    assert!(questions[0].contains("pdfcraft"));
    assert!(questions[1].contains("gridcraft/grid.info"));
    assert!(questions[2].contains("pdfcraft"));
    // The approved lookups ran, the denied one did not, and the repeated pdfcraft lookup ran
    // without a question of its own.
    let calls = peer
        .requests()
        .iter()
        .filter(|request| *request == "tools/call")
        .count();
    assert_eq!(
        calls, 3,
        "three approved lookups, and no call for the denied one"
    );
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
    peer.write_response(json!({
        "jsonrpc": "2.0",
        "error": {"code": -32601, "message": "fixture-error-payload"},
    }));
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

/// The four tools the Craft gateway publishes, with the schemas it publishes upstream.
fn gateway_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "craft_list_apps",
            "inputSchema": {"type": "object", "properties": {}},
            "annotations": {"readOnlyHint": true},
        }),
        json!({
            "name": "craft_find_tools",
            "inputSchema": {
                "type": "object",
                "properties": {"query": {"type": "string"}, "app": {"type": "string"}},
                "required": ["query"],
            },
            "annotations": {"readOnlyHint": true},
        }),
        json!({
            "name": "craft_describe_tool",
            "inputSchema": {
                "type": "object",
                "properties": {"app": {"type": "string"}, "tool": {"type": "string"}},
                "required": ["app", "tool"],
            },
            "annotations": {"readOnlyHint": true},
        }),
        json!({
            "name": "craft_call_tool",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": {"type": "string"},
                    "tool": {"type": "string"},
                    "arguments": {"type": "object"},
                    "timeoutSeconds": {"type": "integer", "minimum": 1, "maximum": 3600},
                },
                "required": ["app", "tool"],
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": true},
        }),
    ]
}

/// One app tool that wants a page number.
fn recognize_definition() -> Value {
    json!({
        "name": "recognize",
        "description": "Recognise the text on one page",
        "inputSchema": {
            "type": "object",
            "properties": {"page": {"type": "integer"}},
            "required": ["page"],
            "additionalProperties": false,
        },
    })
}

struct ScriptedRun {
    questions: Vec<String>,
    /// What each approval dialog explained, in the order it was shown.
    explanations: Vec<String>,
    events: Vec<ChatEvent>,
}

/// Run one answer whose model asks for these calls in order, approving every question once.
///
/// The profile is the ordinary user profile: these tests are about which gateway operation reaches
/// the app, so the sandbox ceiling is exercised by the broker's own tests instead. Every question
/// goes through the real dialog, so what a person would read is part of the test.
fn run_scripted(model: &mut Model, calls: Vec<rc_llm::ToolCall>) -> ScriptedRun {
    run_scripted_rounds(model, calls.into_iter().map(|call| vec![call]).collect())
}

/// The same, with several calls per round: a real answer may propose more than one.
fn run_scripted_rounds(model: &mut Model, rounds: Vec<Vec<rc_llm::ToolCall>>) -> ScriptedRun {
    run_scripted_answering(model, rounds, &[ApprovalDecision::Once])
}

/// The ordinary user profile with the task approvals the owner has already given.
///
/// The fixture model starts from the default policy, which would refuse before it ever asked; these
/// tests are about which gateway operation reaches the app, so the profile is the ordinary user one.
/// What the owner approved for the task is carried over, which is what makes a second answer a
/// continuation of the first instead of a fresh run.
fn user_profile_with_approvals(policy: &rc_core::policy::Policy) -> rc_core::policy::Policy {
    let mut profile = rc_core::policy::Policy::for_user_profile(None);
    for key in policy.scope_approvals() {
        profile.approve_scope_for_session(key.server.clone(), key.scope.clone());
    }
    for (_key, held) in policy.reviewed_targets() {
        profile.approve_target_for_session(held.clone());
    }
    profile
}

/// One answer answered with these decisions, in the order the questions come; the last one repeats.
///
/// This is the application's own shape rather than a shortcut: the policy the model holds is **not**
/// reset, and what the worker reports — a scope approved for the task, with the definition it
/// covers — is applied to it exactly where `poll_chat` applies it. A test can therefore answer one
/// answer "for the session" and run the next answer on the approvals the owner really gave.
fn run_scripted_answering(
    model: &mut Model,
    rounds: Vec<Vec<rc_llm::ToolCall>>,
    decisions: &[ApprovalDecision],
) -> ScriptedRun {
    model.policy = user_profile_with_approvals(&model.policy);
    let round = model.tool_round();
    let mut next = rounds.into_iter();
    let mut questions = Vec::new();
    let mut explanations = Vec::new();
    let mut events = Vec::new();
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
                let asked = questions.len();
                questions.push(question.clone());
                assert!(model.ask_tool_question(offered, arguments, question, origin, reply));
                let Some(crate::model::Dialog::AgentApproval(dialog)) = model.top_dialog() else {
                    panic!("expected the approval dialog");
                };
                explanations.push(dialog.pending.explanation.clone());
                let id = dialog.chat_tool.expect("a question the owner answers");
                let decision = decisions
                    .get(asked)
                    .or(decisions.last())
                    .copied()
                    .unwrap_or(ApprovalDecision::Once);
                assert!(model.answer_tool_question(
                    id,
                    decision,
                    crate::model::policy::CONFIRM_WORD
                ));
                model.prune_tool_dialogs();
            }
            ChatEvent::ScopeApproved {
                server,
                scope,
                reviewed,
            } => {
                // What the window does with the report: the approval outlives this answer, and so
                // does the definition the owner read when the answer covered one.
                match &reviewed {
                    Some(reviewed) => {
                        model
                            .policy
                            .approve_target_for_session((**reviewed).clone());
                    }
                    None => {
                        model
                            .policy
                            .approve_scope_for_session(server.as_str(), scope.as_str());
                    }
                }
                events.push(ChatEvent::ScopeApproved {
                    server,
                    scope,
                    reviewed,
                });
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
                tool_calls: next.next().unwrap_or_default(),
            })
        },
    )
    .expect("the tool loop reaches its final answer");
    model.drain_chat_audit();
    ScriptedRun {
        questions,
        explanations,
        events,
    }
}

#[test]
fn a_nested_call_runs_the_definition_that_was_described_and_checked_again() {
    let (peer, mut model) = Peer::start_with(gateway_definitions());
    peer.describe(&recognize_definition());
    let run = run_scripted(
        &mut model,
        vec![
            rc_llm::ToolCall::new(
                "notes__craft_describe_tool",
                json!({"app": "pdfcraft", "tool": "recognize"}),
            ),
            rc_llm::ToolCall::new(
                "notes__craft_call_tool",
                json!({"app": "pdfcraft", "tool": "recognize", "arguments": {"page": 1}}),
            ),
        ],
    );

    assert_eq!(run.questions.len(), 2, "{:?}", run.questions);
    // The second question is the one a person answers about running the app's tool, and it has to
    // say what runs and that the answer covers one call.
    assert!(
        run.questions[1].contains("pdfcraft"),
        "{}",
        run.questions[1]
    );
    assert!(
        run.questions[1].contains("recognize"),
        "{}",
        run.questions[1]
    );
    assert!(
        run.questions[1].contains("this call only"),
        "{}",
        run.questions[1]
    );
    // The dialog a person reads is the localized one for what this call does — a description in
    // one case, a nested execution in the other — and it shows the arguments beside the question.
    // (This test model echoes keys instead of translating them; `i18n_keys` guards the packs.)
    assert!(
        run.explanations[0].starts_with("agent.tool.craft_lookup"),
        "{}",
        run.explanations[0]
    );
    assert!(
        run.explanations[1].starts_with("agent.tool.craft_nested"),
        "{}",
        run.explanations[1]
    );
    assert!(
        run.explanations[1].contains("recognize"),
        "the app tool is shown with the question: {}",
        run.explanations[1]
    );
    assert!(
        run.explanations[1].contains("page"),
        "the arguments are shown with the question: {}",
        run.explanations[1]
    );

    // The gateway describes the tool twice on purpose: once for the model, once to prove that the
    // definition the owner approved is still the one the app would run.
    assert_eq!(
        peer.called_tools(),
        [
            "craft_describe_tool",
            "craft_describe_tool",
            "craft_call_tool"
        ]
    );
    let (_, dispatched) = peer.calls().pop().unwrap();
    assert_eq!(
        dispatched,
        json!({"app": "pdfcraft", "tool": "recognize", "arguments": {"page": 1}}),
        "the app and tool come from the reviewed definition, the arguments from the model"
    );

    let audit = model.audit().read();
    let notes: Vec<&str> = audit
        .iter()
        .filter(|event| event.operation == "tool:craft_call_tool")
        .map(|event| event.note.as_str())
        .collect();
    assert!(
        notes
            .iter()
            .any(|note| note.contains("Craft nested target")),
        "the decision is correlated with the reviewed definition: {notes:?}"
    );
}

/// The model's description call of one app tool, through the named gateway.
fn describe_call_on(server: &str, app: &str, tool: &str) -> rc_llm::ToolCall {
    rc_llm::ToolCall::new(
        format!("{server}__craft_describe_tool"),
        json!({"app": app, "tool": tool}),
    )
}

/// The model's nested call of one app tool, through the named gateway.
fn nested_call_on(server: &str, app: &str, tool: &str, arguments: Value) -> rc_llm::ToolCall {
    rc_llm::ToolCall::new(
        format!("{server}__craft_call_tool"),
        json!({"app": app, "tool": tool, "arguments": arguments}),
    )
}

/// The model's description call for one app tool.
fn describe_call(app: &str, tool: &str) -> rc_llm::ToolCall {
    rc_llm::ToolCall::new(
        "notes__craft_describe_tool",
        json!({"app": app, "tool": tool}),
    )
}

/// The model's nested call of one app tool.
fn nested_call(app: &str, tool: &str, arguments: Value) -> rc_llm::ToolCall {
    rc_llm::ToolCall::new(
        "notes__craft_call_tool",
        json!({"app": app, "tool": tool, "arguments": arguments}),
    )
}

/// Every reason a call in this answer was refused, in the order it happened.
fn refusals(run: &ScriptedRun) -> Vec<&str> {
    run.events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Tool(ToolNote::Refused { reason, .. }) => Some(reason.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_target_approved_for_the_task_is_bound_in_the_next_answer_without_a_description() {
    // TR.3: the owner approves one reviewed definition *for the session*. The next answer has to be
    // able to run it without describing it again — and it is still the app's own definition that
    // runs, because the dispatch connection re-describes the tool before anything is sent.
    let (peer, mut model) = Peer::start_with(gateway_definitions());
    peer.describe(&recognize_definition());
    let first = run_scripted_answering(
        &mut model,
        vec![
            vec![describe_call("pdfcraft", "recognize")],
            vec![nested_call("pdfcraft", "recognize", json!({"page": 1}))],
        ],
        // The description reaches one app and starts its server, so it is answered once. The call
        // is the answer that may be remembered: this exact definition, for this session.
        &[ApprovalDecision::Once, ApprovalDecision::Always],
    );
    assert_eq!(first.questions.len(), 2, "{:?}", first.questions);
    let held: Vec<(String, String)> = model
        .policy
        .scope_approvals()
        .map(|key| (key.server.clone(), key.scope.clone()))
        .collect();
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(
        held[0].0, "notes",
        "the approval names the gateway that answered"
    );
    assert!(
        held[0].1.starts_with("pdfcraft/recognize@"),
        "the approval names the definition a person read: {held:?}"
    );
    assert!(
        model.policy.reviewed_target("notes", &held[0].1).is_some(),
        "the definition itself is kept beside the approval"
    );

    // The next answer names the same app tool and nothing else.
    let second = run_scripted_answering(
        &mut model,
        vec![vec![nested_call(
            "pdfcraft",
            "recognize",
            json!({"page": 2}),
        )]],
        &[],
    );
    assert!(
        second.questions.is_empty(),
        "the approved definition is not a question again: {:?}",
        second.questions
    );
    assert_eq!(
        model.policy.scope_approvals().count(),
        1,
        "a reuse writes no second approval"
    );
    assert_eq!(
        peer.called_tools(),
        [
            "craft_describe_tool", // the first answer: the definition, for the model
            "craft_describe_tool", // … and again on the connection that would run it
            "craft_call_tool",     // the approved call
            "craft_describe_tool", // the second answer: re-checked, with no new description
            "craft_call_tool",     // … and run
        ],
        "the model never described the tool again"
    );
    let (_, dispatched) = peer.calls().pop().unwrap();
    assert_eq!(
        dispatched,
        json!({"app": "pdfcraft", "tool": "recognize", "arguments": {"page": 2}}),
        "the app and tool come from the held definition, the arguments from this answer"
    );
    // The second call is audited as what it is: the definition the owner approved for the task, not
    // a question somebody answered again.
    let audit = model.audit().read();
    let notes: Vec<&str> = audit
        .iter()
        .filter(|event| event.operation == "tool:craft_call_tool")
        .map(|event| event.note.as_str())
        .collect();
    let last = notes.last().copied().unwrap_or_default();
    assert!(
        last.contains("approved for this task"),
        "the reuse is reported as the task approval it is: {notes:?}"
    );
}

#[test]
fn a_second_gateway_asks_for_the_same_definition_the_first_was_approved_for() {
    // Two configured gateways are two peers, even when both publish the same app, tool and
    // definition — which is exactly what the scope string names. An answer a person gave about one
    // installation must not silence the question about another, so the approval is keyed by the
    // gateway as well, and the second answer has to be asked.
    let first = Peer::publishing(gateway_definitions());
    let second = Peer::publishing(gateway_definitions());
    first.describe(&recognize_definition());
    second.describe(&recognize_definition());
    let path = first.dir.path().to_path_buf();
    let mut model = Model::for_test(
        Settings::default(),
        Location::local(&path),
        Location::local(&path),
    );
    model.set_audit(rc_core::audit::AuditLog::new(path.join("audit.log"), true));
    first.attach(&mut model, "craft");
    second.attach(&mut model, "craft-scratch");

    let approved = run_scripted_answering(
        &mut model,
        vec![
            vec![describe_call_on("craft", "pdfcraft", "recognize")],
            vec![nested_call_on(
                "craft",
                "pdfcraft",
                "recognize",
                json!({"page": 1}),
            )],
        ],
        &[ApprovalDecision::Once, ApprovalDecision::Always],
    );
    assert_eq!(approved.questions.len(), 2, "{:?}", approved.questions);
    let held: Vec<String> = model
        .policy
        .scope_approvals()
        .map(|key| key.to_string())
        .collect();
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(
        held[0].starts_with("craft · pdfcraft/recognize@"),
        "{held:?}"
    );

    // The other gateway publishes the same thing, and its turn must still be a question: this
    // answer describes the tool through it (as a model would), and asks.
    let other = run_scripted_answering(
        &mut model,
        vec![
            vec![describe_call_on("craft-scratch", "pdfcraft", "recognize")],
            vec![nested_call_on(
                "craft-scratch",
                "pdfcraft",
                "recognize",
                json!({"page": 1}),
            )],
        ],
        &[ApprovalDecision::Once],
    );
    assert_eq!(
        other.questions.len(),
        2,
        "another gateway is another decision: {:?}",
        other.questions
    );
    assert!(
        model
            .policy
            .reviewed_targets()
            .all(|(key, _)| key.server != "craft-scratch"),
        "the second gateway holds nothing it was not given"
    );
    // Both connections really ran their own call, so the question was about a live peer and not a
    // refusal that happened to look like one.
    let dispatched = |peer: &Peer| {
        peer.calls()
            .into_iter()
            .filter(|(tool, arguments)| {
                tool == "craft_call_tool" && arguments["tool"] == json!("recognize")
            })
            .count()
    };
    assert_eq!(dispatched(&first), 1, "the approved gateway ran its call");
    assert_eq!(
        dispatched(&second),
        1,
        "… and so did the other, after its own answer"
    );
}

#[test]
fn a_held_definition_that_changed_in_the_app_never_runs_in_a_later_answer() {
    // The reason reuse is safe at all: the definition is not trusted because it was approved
    // earlier, it is checked against the app on the connection that would run it. An app that
    // changed its tool refuses the call, and the model is told to describe it again.
    let (peer, mut model) = Peer::start_with(gateway_definitions());
    peer.describe(&recognize_definition());
    let first = run_scripted_answering(
        &mut model,
        vec![
            vec![describe_call("pdfcraft", "recognize")],
            vec![nested_call("pdfcraft", "recognize", json!({"page": 1}))],
        ],
        &[ApprovalDecision::Once, ApprovalDecision::Always],
    );
    assert_eq!(first.questions.len(), 2, "{:?}", first.questions);
    assert_eq!(model.policy.scope_approvals().count(), 1);

    // Between the two answers the app publishes a different definition for the same tool name.
    peer.describe(&json!({
        "name": "recognize",
        "description": "Recognise the text on one page",
        "inputSchema": {
            "type": "object",
            "properties": {"page": {"type": "integer"}, "overwrite": {"type": "boolean"}},
            "required": ["page"],
        },
    }));
    let second = run_scripted_answering(
        &mut model,
        vec![vec![nested_call(
            "pdfcraft",
            "recognize",
            json!({"page": 2}),
        )]],
        &[],
    );
    assert!(
        second.questions.is_empty(),
        "the approval still stands for the definition that was approved: {:?}",
        second.questions
    );
    assert_eq!(
        peer.called_tools(),
        [
            "craft_describe_tool",
            "craft_describe_tool",
            "craft_call_tool",
            "craft_describe_tool",
        ],
        "nothing was dispatched against the changed definition"
    );
    let refused = refusals(&second);
    assert!(
        refused.iter().any(|reason| reason.contains("changed")),
        "{refused:?}"
    );
    assert!(
        refused
            .iter()
            .any(|reason| reason.contains("describe it again")),
        "the model is told how to fix it: {refused:?}"
    );
}

#[test]
fn a_nested_call_answered_once_leaves_nothing_for_the_next_answer() {
    // "For this session" is the answer that stores a definition. "Once" authorizes one call that is
    // already bound in this answer; nothing about it outlives the request that produced it.
    let (peer, mut model) = Peer::start_with(gateway_definitions());
    peer.describe(&recognize_definition());
    let first = run_scripted_answering(
        &mut model,
        vec![
            vec![describe_call("pdfcraft", "recognize")],
            vec![nested_call("pdfcraft", "recognize", json!({"page": 1}))],
        ],
        &[ApprovalDecision::Once],
    );
    assert_eq!(first.questions.len(), 2, "{:?}", first.questions);
    assert!(
        model.policy.reviewed_targets().next().is_none(),
        "a one-call answer keeps no definition"
    );
    assert_eq!(model.policy.scope_approvals().count(), 0);

    // The next answer cannot bind the call to anything, so the gateway is never reached.
    let second = run_scripted_answering(
        &mut model,
        vec![vec![nested_call(
            "pdfcraft",
            "recognize",
            json!({"page": 2}),
        )]],
        &[],
    );
    assert!(
        second.questions.is_empty(),
        "a call nothing was reviewed for is refused, not asked: {:?}",
        second.questions
    );
    let refused = refusals(&second);
    assert!(
        refused
            .iter()
            .any(|reason| reason.contains("craft_describe_tool")),
        "{refused:?}"
    );
    assert_eq!(
        peer.called_tools(),
        [
            "craft_describe_tool",
            "craft_describe_tool",
            "craft_call_tool",
        ],
        "the second answer sent nothing"
    );
}

#[test]
fn a_dispatcher_approved_for_the_task_runs_its_command_in_a_later_answer() {
    // A dispatcher's definition says which commands are *possible*; the app's own list says which
    // one this call runs. Both are held together by the approval, and both are checked again on the
    // dispatch connection, so a later answer can run the command without reading the list itself.
    let (peer, mut model) = Peer::start_with(gateway_definitions());
    peer.describe_tool("execute_command", &dispatcher_definition());
    peer.describe_tool("list_commands", &command_list_definition());
    peer.answer("list_commands", &gridcraft_catalogue());
    let first = run_scripted_answering(
        &mut model,
        vec![
            vec![
                describe_call("gridcraft", "execute_command"),
                describe_call("gridcraft", "list_commands"),
            ],
            vec![
                nested_call("gridcraft", "list_commands", json!({})),
                nested_call(
                    "gridcraft",
                    "execute_command",
                    json!({"command": "cell.set", "params": {"cell": "B2", "input": 4}}),
                ),
            ],
        ],
        // The two descriptions and the list are answered for one answer; the command is the
        // decision that is remembered.
        &[
            ApprovalDecision::Once,
            ApprovalDecision::Once,
            ApprovalDecision::Once,
            ApprovalDecision::Always,
        ],
    );
    assert_eq!(first.questions.len(), 4, "{:?}", first.questions);

    let second = run_scripted_answering(
        &mut model,
        vec![vec![nested_call(
            "gridcraft",
            "execute_command",
            json!({"command": "file.save"}),
        )]],
        &[],
    );
    assert!(
        second.questions.is_empty(),
        "the approved definition is not a question again: {:?}",
        second.questions
    );
    assert_eq!(
        &peer.called_tools()[8..],
        [
            "craft_describe_tool", // the dispatcher, re-checked before this call
            "craft_describe_tool", // the listing tool whose list the call is checked against
            "craft_call_tool",     // the list, read again on the dispatch connection
            "craft_call_tool",     // … and the command
        ],
        "the model described nothing and read nothing; the checks still ran"
    );
    let dispatched = peer
        .calls()
        .into_iter()
        .filter(|(tool, arguments)| {
            tool == "craft_call_tool" && arguments["tool"] == json!("execute_command")
        })
        .map(|(_, arguments)| arguments)
        .collect::<Vec<_>>();
    assert_eq!(dispatched.len(), 2, "{dispatched:?}");
    assert_eq!(dispatched[1]["arguments"]["command"], json!("file.save"));
}

#[test]
fn an_app_tool_that_changed_after_the_approval_never_runs() {
    let (peer, mut model) = Peer::start_with(gateway_definitions());
    let changed = json!({
        "name": "recognize",
        "description": "Recognise the text on one page",
        "inputSchema": {
            "type": "object",
            "properties": {"page": {"type": "integer"}, "overwrite": {"type": "boolean"}},
            "required": ["page"],
        },
    });
    // The model is shown the first definition; the live app answers with the second one.
    peer.describe_sequence(&[recognize_definition(), changed]);
    let run = run_scripted(
        &mut model,
        vec![
            rc_llm::ToolCall::new(
                "notes__craft_describe_tool",
                json!({"app": "pdfcraft", "tool": "recognize"}),
            ),
            rc_llm::ToolCall::new(
                "notes__craft_call_tool",
                json!({"app": "pdfcraft", "tool": "recognize", "arguments": {"page": 1}}),
            ),
            // A second attempt must not inherit the approval of a definition nobody reviewed.
            rc_llm::ToolCall::new(
                "notes__craft_call_tool",
                json!({"app": "pdfcraft", "tool": "recognize", "arguments": {"page": 1}}),
            ),
        ],
    );

    assert_eq!(
        peer.called_tools(),
        ["craft_describe_tool", "craft_describe_tool"],
        "a changed definition is refused before the dispatcher is reached"
    );
    let refused: Vec<&str> = run
        .events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Tool(ToolNote::Refused { reason, .. }) => Some(reason.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        refused.iter().any(|reason| reason.contains("changed")),
        "{refused:?}"
    );
    // The review is dropped, not the gateway's approval: the model has to describe it again.
    assert!(
        refused
            .iter()
            .any(|reason| reason.contains("craft_describe_tool")),
        "{refused:?}"
    );
    assert_eq!(
        run.questions.len(),
        2,
        "the second attempt asks for nothing new"
    );
}

#[test]
fn arguments_the_described_schema_forbids_never_reach_the_gateway() {
    let (peer, mut model) = Peer::start_with(gateway_definitions());
    peer.describe(&recognize_definition());
    let run = run_scripted(
        &mut model,
        vec![
            rc_llm::ToolCall::new(
                "notes__craft_describe_tool",
                json!({"app": "pdfcraft", "tool": "recognize"}),
            ),
            // `page` is required by the definition the owner approved.
            rc_llm::ToolCall::new(
                "notes__craft_call_tool",
                json!({"app": "pdfcraft", "tool": "recognize", "arguments": {}}),
            ),
        ],
    );
    assert_eq!(
        peer.called_tools(),
        ["craft_describe_tool"],
        "invalid arguments are refused before the live check and the dispatch"
    );
    let refused: Vec<&str> = run
        .events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Tool(ToolNote::Refused { reason, .. }) => Some(reason.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        refused.iter().any(|reason| reason.contains("schema")),
        "{refused:?}"
    );
}

#[test]
fn a_nested_call_for_a_tool_nobody_described_never_reaches_the_gateway() {
    let (peer, mut model) = Peer::start_with(gateway_definitions());
    let run = run_scripted(
        &mut model,
        vec![rc_llm::ToolCall::new(
            "notes__craft_call_tool",
            json!({"app": "pdfcraft", "tool": "recognize", "arguments": {"page": 1}}),
        )],
    );
    assert!(peer.called_tools().is_empty(), "no request is sent at all");
    assert!(run.questions.is_empty(), "there is nothing to approve yet");
    let refused: Vec<&str> = run
        .events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Tool(ToolNote::Refused { reason, .. }) => Some(reason.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        refused
            .iter()
            .any(|reason| reason.contains("craft_describe_tool")),
        "{refused:?}"
    );
}

#[test]
fn one_session_serves_an_answer_and_the_next_answer_opens_its_own() {
    // Measured against the real Craft apps: a document opened on one connection is gone on the
    // next (`documents: []`), because a new connection is a new app process. So the answer's calls
    // share one session — and a new answer still starts from a clean one.
    let (peer, mut model) = Peer::start();
    run_scripted(
        &mut model,
        vec![
            rc_llm::ToolCall::new("notes__read_note", json!({"id": 1})),
            rc_llm::ToolCall::new("notes__read_note", json!({"id": 2})),
        ],
    );
    let initializes = |peer: &Peer| {
        peer.requests()
            .iter()
            .filter(|line| *line == "initialize")
            .count()
    };
    assert_eq!(
        initializes(&peer),
        1,
        "both calls of one answer used the same session: {:?}",
        peer.requests()
    );
    assert_eq!(
        peer.called_tools(),
        ["read_note", "read_note"],
        "both calls really ran"
    );
    run_scripted(
        &mut model,
        vec![rc_llm::ToolCall::new("notes__read_note", json!({"id": 3}))],
    );
    assert_eq!(
        initializes(&peer),
        1,
        "the session belongs to the working context, not to one answer: {:?}",
        peer.requests()
    );
}

/// GridCraft's generic dispatcher, as the real app publishes it.
fn dispatcher_definition() -> Value {
    json!({
        "name": "execute_command",
        "description": "Run ANY GridCraft command by id with JSON params",
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "command": {"type": "string"},
                "doc": {"type": "integer", "minimum": 0},
                "params": {"type": "object"},
            },
            "required": ["command"],
        },
    })
}

/// The app's own command listing tool.
fn command_list_definition() -> Value {
    json!({
        "name": "list_commands",
        "description": "List GridCraft commands: id, label, ribbon path, a parameter description",
        "inputSchema": {"type": "object", "properties": {"search": {"type": "string"}}},
    })
}

fn gridcraft_catalogue() -> Value {
    json!([
        {"enabled": true, "id": "cell.set", "label": "Enter text", "menu": ["Home"], "params": "{cell, input}"},
        {"enabled": true, "id": "file.save", "label": "Save", "menu": ["File"], "params": "{path?}"},
    ])
}

#[test]
fn a_dispatcher_call_runs_only_a_command_the_app_lists_and_checks_it_again() {
    let (peer, mut model) = Peer::start_with(gateway_definitions());
    peer.describe_tool("execute_command", &dispatcher_definition());
    peer.describe_tool("list_commands", &command_list_definition());
    peer.answer("list_commands", &gridcraft_catalogue());
    let run = run_scripted_rounds(
        &mut model,
        vec![
            vec![
                rc_llm::ToolCall::new(
                    "notes__craft_describe_tool",
                    json!({"app": "gridcraft", "tool": "execute_command"}),
                ),
                rc_llm::ToolCall::new(
                    "notes__craft_describe_tool",
                    json!({"app": "gridcraft", "tool": "list_commands"}),
                ),
            ],
            vec![
                // The app's own list, read through the same reviewed route.
                rc_llm::ToolCall::new(
                    "notes__craft_call_tool",
                    json!({"app": "gridcraft", "tool": "list_commands", "arguments": {}}),
                ),
                // … and then a command that list publishes.
                rc_llm::ToolCall::new(
                    "notes__craft_call_tool",
                    json!({
                        "app": "gridcraft",
                        "tool": "execute_command",
                        "arguments": {"command": "cell.set", "params": {"cell": "B2", "input": 4}},
                    }),
                ),
                // A command it does not publish.
                rc_llm::ToolCall::new(
                    "notes__craft_call_tool",
                    json!({
                        "app": "gridcraft",
                        "tool": "execute_command",
                        "arguments": {"command": "sheet.deleteEverything"},
                    }),
                ),
            ],
        ],
    );

    // Four questions: two descriptions, the list, and the command. The invented command never gets
    // as far as a question or a request.
    assert_eq!(run.questions.len(), 4, "{:?}", run.questions);
    assert!(
        run.questions[3].contains("cell.set"),
        "{}",
        run.questions[3]
    );
    assert!(
        run.questions[3].contains("checked again just before the call"),
        "{}",
        run.questions[3]
    );
    assert_eq!(
        peer.called_tools(),
        [
            "craft_describe_tool", // the dispatcher, for the model
            "craft_describe_tool", // the app's command list, for the model
            "craft_describe_tool", // the list's own definition, re-checked before its call
            "craft_call_tool",     // … and the list itself
            "craft_describe_tool", // the dispatcher's definition, re-checked before the command
            "craft_describe_tool", // the listing tool's definition, re-checked before reuse
            "craft_call_tool",     // the list read again, on the same session, before the command
            "craft_call_tool",     // the command
        ],
        "nothing else was sent"
    );
    let dispatched = peer
        .calls()
        .into_iter()
        .filter(|(tool, arguments)| {
            tool == "craft_call_tool" && arguments["tool"] == json!("execute_command")
        })
        .map(|(_, arguments)| arguments)
        .collect::<Vec<_>>();
    assert_eq!(dispatched.len(), 1, "{dispatched:?}");
    assert_eq!(dispatched[0]["arguments"]["command"], json!("cell.set"));
    let refused: Vec<&str> = run
        .events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Tool(ToolNote::Refused { reason, .. }) => Some(reason.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        refused
            .iter()
            .any(|reason| reason.contains("sheet.deleteEverything")),
        "{refused:?}"
    );
}

#[test]
fn a_command_the_app_stopped_listing_between_the_review_and_the_call_is_refused() {
    let (peer, mut model) = Peer::start_with(gateway_definitions());
    peer.describe_tool("execute_command", &dispatcher_definition());
    peer.describe_tool("list_commands", &command_list_definition());
    peer.answer("list_commands", &gridcraft_catalogue());
    model.policy = rc_core::policy::Policy::for_user_profile(None);
    let round = model.tool_round();
    let mut next = vec![
        rc_llm::ToolCall::new(
            "notes__craft_describe_tool",
            json!({"app": "gridcraft", "tool": "execute_command"}),
        ),
        rc_llm::ToolCall::new(
            "notes__craft_describe_tool",
            json!({"app": "gridcraft", "tool": "list_commands"}),
        ),
        rc_llm::ToolCall::new(
            "notes__craft_call_tool",
            json!({"app": "gridcraft", "tool": "list_commands", "arguments": {}}),
        ),
        rc_llm::ToolCall::new(
            "notes__craft_call_tool",
            json!({
                "app": "gridcraft",
                "tool": "execute_command",
                "arguments": {"command": "cell.set"},
            }),
        ),
    ]
    .into_iter();
    let mut asked = 0;
    let mut events = Vec::new();
    run_tool_loop(
        &round,
        &mut Vec::new(),
        &StreamControl::default(),
        &mut |event| match event {
            ChatEvent::ToolQuestion {
                question, reply, ..
            } => {
                asked += 1;
                // After the owner approves the command, the app's list changes: the command it
                // named is no longer there. The transport has to notice before dispatch.
                if question.contains("cell.set") {
                    peer.answer("list_commands", &json!([{"id": "file.save"}]));
                }
                assert!(reply.send(ApprovalDecision::Once, crate::model::policy::CONFIRM_WORD));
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
                tool_calls: next.next().into_iter().collect(),
            })
        },
    )
    .expect("the tool loop reaches its final answer");
    model.drain_chat_audit();
    assert_eq!(
        asked, 4,
        "the command was approved before its list was re-read"
    );
    let dispatched = peer
        .calls()
        .into_iter()
        .filter(|(tool, arguments)| {
            tool == "craft_call_tool" && arguments["tool"] == json!("execute_command")
        })
        .count();
    assert_eq!(dispatched, 0, "a command that vanished never runs");
    let refused: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Tool(ToolNote::Refused { reason, .. }) => Some(reason.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        refused
            .iter()
            .any(|reason| reason.contains("publishes no command")),
        "{refused:?}"
    );
}

#[test]
fn a_nested_result_cannot_turn_an_unrelated_tool_into_a_catalogue_lookup() {
    let (peer, mut model) = Peer::start_with(gateway_definitions());
    peer.describe_tool("execute_command", &dispatcher_definition());
    peer.describe_tool(
        "create_report",
        &json!({"name": "create_report", "inputSchema": {"type": "object"}}),
    );
    peer.answer("create_report", &gridcraft_catalogue());
    let run = run_scripted_rounds(
        &mut model,
        vec![
            ["execute_command", "create_report"]
                .into_iter()
                .map(|tool| {
                    rc_llm::ToolCall::new(
                        "notes__craft_describe_tool",
                        json!({"app": "gridcraft", "tool": tool}),
                    )
                })
                .collect(),
            vec![
                rc_llm::ToolCall::new(
                    "notes__craft_call_tool",
                    json!({"app": "gridcraft", "tool": "create_report", "arguments": {}}),
                ),
                rc_llm::ToolCall::new(
                    "notes__craft_call_tool",
                    json!({
                        "app": "gridcraft",
                        "tool": "execute_command",
                        "arguments": {"command": "cell.set", "params": {"cell": "B2", "input": 4}},
                    }),
                ),
            ],
        ],
    );
    let report_calls = peer
        .calls()
        .into_iter()
        .filter(|(tool, args)| tool == "craft_call_tool" && args["tool"] == "create_report")
        .count();
    assert_eq!(report_calls, 1, "the owner approved one report");
    assert!(
        run.questions
            .last()
            .unwrap()
            .contains("has not read the app's command list"),
        "{:?}",
        run.questions
    );
}

#[test]
fn a_changed_pdfcraft_parameter_schema_refuses_a_previously_reviewed_command() {
    let (peer, mut model) = Peer::start_with(gateway_definitions());
    peer.describe_tool(
        "command_run",
        &json!({
            "name": "command_run",
            "inputSchema": {
                "type": "object",
                "properties": {"id": {"type": "string"}, "params": {"type": "object"}},
                "required": ["id"]
            }
        }),
    );
    peer.describe_tool(
        "command_list",
        &json!({
            "name": "command_list",
            "inputSchema": {"type": "object", "properties": {"doc": {"type": "integer"}}}
        }),
    );
    let catalogue = |minimum| {
        json!({"commands": [{
            "id": "page.insert_blank",
            "tool": "page_insert_blank",
            "enabled": true,
            "params": {
                "type": "object",
                "properties": {"doc": {"type": "integer"}, "at": {"type": "integer", "minimum": minimum}},
                "required": ["doc", "at"]
            }
        }]})
    };
    peer.answer("command_list", &catalogue(1));
    model.policy = rc_core::policy::Policy::for_user_profile(None);
    let round = model.tool_round();
    let query = json!({"app": "pdfcraft", "tool": "command_list", "arguments": {"doc": 7}});
    let mut next = vec![
        rc_llm::ToolCall::new(
            "notes__craft_describe_tool",
            json!({"app": "pdfcraft", "tool": "command_list"}),
        ),
        rc_llm::ToolCall::new("notes__craft_call_tool", query.clone()),
        rc_llm::ToolCall::new(
            "notes__craft_describe_tool",
            json!({"app": "pdfcraft", "tool": "command_run"}),
        ),
        rc_llm::ToolCall::new(
            "notes__craft_call_tool",
            json!({
                "app": "pdfcraft",
                "tool": "command_run",
                "arguments": {"id": "page.insert_blank", "params": {"doc": 7, "at": 1}}
            }),
        ),
    ]
    .into_iter();
    let mut events = Vec::new();
    run_tool_loop(
        &round,
        &mut Vec::new(),
        &StreamControl::default(),
        &mut |event| match event {
            ChatEvent::ToolQuestion {
                question, reply, ..
            } => {
                if question.contains("page.insert_blank") {
                    peer.answer("command_list", &catalogue(2));
                }
                assert!(reply.send(ApprovalDecision::Once, ""));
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
                tool_calls: next.next().into_iter().collect(),
                reasoning: None,
            })
        },
    )
    .unwrap();
    let app_calls: Vec<_> = peer
        .calls()
        .into_iter()
        .filter(|(tool, _)| tool == "craft_call_tool")
        .map(|(_, arguments)| arguments)
        .collect();
    assert_eq!(app_calls, [query.clone(), query]);
    assert!(events.iter().any(|event| matches!(
        event,
        ChatEvent::Tool(ToolNote::Refused {reason, ..}) if reason.contains("parameter schema changed")
    )));
}

#[test]
fn a_dispatcher_named_command_that_is_not_an_identifier_never_reaches_the_gateway() {
    let (peer, mut model) = Peer::start_with(gateway_definitions());
    peer.describe(&dispatcher_definition());
    let before = peer.called_tools().len();
    let run = run_scripted(
        &mut model,
        vec![
            rc_llm::ToolCall::new(
                "notes__craft_describe_tool",
                json!({"app": "gridcraft", "tool": "execute_command"}),
            ),
            rc_llm::ToolCall::new(
                "notes__craft_call_tool",
                json!({
                    "app": "gridcraft",
                    "tool": "execute_command",
                    "arguments": {"command": "rm -rf /"},
                }),
            ),
        ],
    );
    // Only the description reached the fixture: the command was refused before anything was named.
    assert_eq!(peer.called_tools().len(), before + 1, "{:?}", peer.calls());
    assert_eq!(run.questions.len(), 1);
    let refused: Vec<&str> = run
        .events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Tool(ToolNote::Refused { reason, .. }) => Some(reason.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        refused.iter().any(|reason| reason.contains("commands")),
        "{refused:?}"
    );
}

#[test]
fn a_second_message_continues_the_app_session_and_clearing_the_chat_ends_it() {
    let (peer, mut model) = Peer::start();
    let initializes = |peer: &Peer| {
        peer.requests()
            .iter()
            .filter(|line| *line == "initialize")
            .count()
    };
    run_scripted(
        &mut model,
        vec![rc_llm::ToolCall::new("notes__read_note", json!({"id": 1}))],
    );
    let first = model.mcp_sessions();
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0].server, "notes");
    assert_eq!(initializes(&peer), 1);

    // The next message is another answer — and must not start a new app process, or the work the
    // first one did would be gone.
    run_scripted(
        &mut model,
        vec![rc_llm::ToolCall::new("notes__read_note", json!({"id": 2}))],
    );
    assert_eq!(
        initializes(&peer),
        1,
        "the second message reused the session: {:?}",
        peer.requests()
    );
    let second = model.mcp_sessions();
    assert!(second[0].calls > first[0].calls || second[0].last_used >= first[0].last_used);
    // The page a person reads says the session is live.
    let record = model.mcp_catalogue("notes").cloned().unwrap();
    assert!(
        model
            .mcp_server_summary(&record)
            .contains("mcp.session.live"),
        "{}",
        model.mcp_server_summary(&record)
    );

    // The conversation can still save work after the owner declines to close it.
    assert_eq!(model.chat_clear(), CommandOutcome::Ok);
    assert!(
        model.has_dialog(),
        "closing a live session requires confirmation"
    );
    assert_eq!(model.mcp_sessions().len(), 1);
    model.close_top_dialog();
    assert_eq!(model.mcp_sessions().len(), 1);

    // Clearing the conversation ends the work: the session goes and the next message starts fresh.
    assert_eq!(model.chat_clear(), CommandOutcome::Ok);
    assert_eq!(model.confirm_mcp_session_end(), CommandOutcome::Ok);
    assert!(model.mcp_sessions().is_empty());
    run_scripted(
        &mut model,
        vec![rc_llm::ToolCall::new("notes__read_note", json!({"id": 3}))],
    );
    assert_eq!(
        initializes(&peer),
        2,
        "a cleared conversation does not inherit the session: {:?}",
        peer.requests()
    );
    use crate::model::dialogs::McpSessionEnd;
    assert_eq!(
        model.request_mcp_session_end(McpSessionEnd::Server("notes".into())),
        CommandOutcome::Ok
    );
    assert!(matches!(
        model.close_top_dialog(),
        Some(crate::model::Dialog::McpSessionEnd(McpSessionEnd::Server(
            _
        )))
    ));
    assert_eq!(model.mcp_sessions().len(), 1);
    assert_eq!(
        model.request_mcp_session_end(McpSessionEnd::Quit),
        CommandOutcome::Ok
    );
    assert_eq!(model.mcp_sessions().len(), 1);
    assert_eq!(model.confirm_mcp_session_end(), CommandOutcome::Quit);
    assert!(model.mcp_sessions().is_empty());
}

#[test]
fn a_lost_connection_is_reported_and_the_next_call_starts_a_new_session() {
    // The gateway's four tools *and* an ordinary one, so a later message can call something.
    let mut tools = gateway_definitions();
    tools.push(definition());
    let (peer, mut model) = Peer::start_with(tools);
    peer.describe_tool(
        "doc_open",
        &json!({
            "name": "doc_open",
            "inputSchema": {
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"],
            },
        }),
    );
    peer.app_goes_away("doc_open");
    let run = run_scripted(
        &mut model,
        vec![
            rc_llm::ToolCall::new(
                "notes__craft_describe_tool",
                json!({"app": "pdfcraft", "tool": "doc_open"}),
            ),
            rc_llm::ToolCall::new(
                "notes__craft_call_tool",
                json!({"app": "pdfcraft", "tool": "doc_open", "arguments": {"path": "/tmp/x.pdf"}}),
            ),
        ],
    );
    // The person and the model are told what was lost, in words that say the identifiers are void.
    let failures: Vec<&str> = run
        .events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Tool(ToolNote::Failed { error, .. }) => Some(error.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        failures
            .iter()
            .any(|error| error.contains("session was lost")),
        "{failures:?}"
    );
    // The dead session is gone from the working context, and its loss is recorded with what it
    // had been doing.
    assert!(
        model.mcp_sessions().is_empty(),
        "{:?}",
        model.mcp_sessions()
    );
    let losses = model.mcp_session_losses();
    assert_eq!(losses.len(), 1, "{losses:?}");
    assert_eq!(losses[0].server, "notes");
    // A later message opens a new session rather than reusing a connection that is gone.
    let initializes = peer
        .requests()
        .iter()
        .filter(|line| *line == "initialize")
        .count();
    run_scripted(
        &mut model,
        vec![rc_llm::ToolCall::new("notes__read_note", json!({"id": 1}))],
    );
    assert_eq!(
        peer.requests()
            .iter()
            .filter(|line| *line == "initialize")
            .count(),
        initializes + 1
    );
    assert_eq!(model.mcp_sessions().len(), 1);
}
