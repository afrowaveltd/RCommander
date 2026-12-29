//! End-to-end interoperability tests for Milestone 2E.5.
//!
//! These tests use temporary profile directories only, real on-disk SQLite, no network, no model
//! inference and no owner profile. The main scenario starts the real `rcommander external-mcp`
//! binary as a separate child process, speaks newline-delimited JSON-RPC over stdio to it, and
//! uses the separate `rcommander external-sessions` CLI process for owner approval, deterministic
//! execution and revocation. It therefore exercises real separate-process interoperability rather
//! than a simulated in-memory client.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Instant;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_rcommander")
}

struct McpProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl McpProcess {
    fn start(profile: &std::path::Path) -> Self {
        let mut child = Command::new(bin())
            .arg("external-mcp")
            .env("RCOMMANDER_CONFIG_DIR", profile)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn external-mcp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        }
    }

    fn send(&mut self, message: &Value) {
        writeln!(self.stdin, "{}", serde_json::to_string(message).unwrap()).unwrap();
        self.stdin.flush().unwrap();
    }

    fn read(&mut self) -> Value {
        let mut line = String::new();
        let read = self.stdout.read_line(&mut line).unwrap();
        assert!(read > 0, "external-mcp exited before responding");
        serde_json::from_str(line.trim()).unwrap()
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let response = self.read();
        assert_eq!(response["id"], id);
        response
    }

    fn tool(&mut self, name: &str, arguments: Value) -> (Value, bool) {
        let response = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        assert!(
            response.get("error").is_none(),
            "protocol error: {response}"
        );
        let result = &response["result"];
        let is_error = result["isError"].as_bool().unwrap_or(false);
        let payload = if let Some(structured) = result.get("structuredContent") {
            structured.clone()
        } else {
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
        };
        (payload, is_error)
    }

    fn initialize(&mut self) -> Value {
        let response = self.request(
            "initialize",
            json!({
                "protocolVersion": rc_agent::PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "fixture-external-client", "version": "1.0"}
            }),
        );
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        response["result"].clone()
    }

    fn shutdown(mut self) {
        let _ = self.request("shutdown", json!({}));
        drop(self.stdin);
        let status = self.child.wait().expect("wait external-mcp");
        assert!(status.success(), "external-mcp exit status: {status}");
    }
}

fn owner_cli(profile: &std::path::Path, args: &[&str]) -> (Value, i32) {
    let output = Command::new(bin())
        .arg("external-sessions")
        .args(args)
        .arg("--json")
        .env("RCOMMANDER_CONFIG_DIR", profile)
        .output()
        .expect("run owner CLI");
    let value: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "non-JSON CLI output: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (value, output.status.code().unwrap_or(-1))
}

fn credentials(payload: &Value, client_id: &str, client_instance_id: &str) -> Value {
    json!({
        "session_id": payload["session_id"],
        "client_id": client_id,
        "client_instance_id": client_instance_id,
        "client_secret": payload["client_secret"],
    })
}

fn merge_credentials(mut args: Value, creds: &Value) -> Value {
    let object = args.as_object_mut().unwrap();
    for (key, value) in creds.as_object().unwrap() {
        object.insert(key.clone(), value.clone());
    }
    args
}

#[test]
fn separate_process_external_agent_completes_authorized_interoperability_flow() {
    let profile = tempfile::tempdir().unwrap();
    let mut client = McpProcess::start(profile.path());
    let init = client.initialize();
    assert_eq!(init["serverInfo"]["name"], "rcommander-external");

    let tools = client.request("tools/list", json!({}))["result"]["tools"].clone();
    let names: Vec<String> = tools
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_string())
        .collect();
    assert!(names.contains(&"rc_handshake".to_string()));
    assert!(names.contains(&"rc_task_submit".to_string()));
    assert!(
        !names
            .iter()
            .any(|name| name.contains("fs_") || name.contains("shell"))
    );

    let resources = client.request("resources/list", json!({}))["result"]["resources"].clone();
    let uris: Vec<String> = resources
        .as_array()
        .unwrap()
        .iter()
        .map(|resource| resource["uri"].as_str().unwrap().to_string())
        .collect();
    assert!(uris.contains(&"rcommander://external/capabilities".to_string()));
    assert!(uris.contains(&"rcommander://external/protocol".to_string()));

    let (handshake, is_error) = client.tool("rc_handshake", json!({}));
    assert!(!is_error);
    assert_eq!(handshake["schema_version"], 1);
    assert_eq!(handshake["protocol"]["name"], "rcommander-external-agent");
    assert_eq!(handshake["policies"]["self_approval_allowed"], false);

    let (request, is_error) = client.tool(
        "rc_session_request",
        json!({
            "client_id": "hermes-fixture",
            "client_instance_id": "hermes-fixture-1",
            "display_name": "Hermes fixture client",
            "transport": "stdio_mcp",
            "logical_agent_id": "hermes.fixture",
            "serving_provider_id": "fixture-provider",
            "serving_model_id": "fixture-model",
            "requested_permissions": [
                "external.task.submit",
                "external.task.inspect",
                "external.evidence.retrieve",
                "continuation.event.inspect",
                "continuation.event.acknowledge",
                "continuation.inspect"
            ],
            "requested_task_types": ["capability_summary", "bounded_text_analysis"],
            "requested_duration_seconds": 3600,
            "note": "Milestone 2E.5 separate-process fixture"
        }),
    );
    assert!(!is_error, "{request}");
    assert_eq!(request["state"], "awaiting_owner_approval");
    let session_id = request["session_id"].as_str().unwrap().to_string();
    let secret = request["client_secret"].as_str().unwrap().to_string();
    assert!(secret.starts_with("rcs_"));
    let creds = credentials(&request, "hermes-fixture", "hermes-fixture-1");

    let (pending_handshake, is_error) = client.tool("rc_handshake", creds.clone());
    assert!(!is_error);
    assert_eq!(
        pending_handshake["session"]["state"],
        "awaiting_owner_approval"
    );

    // The client cannot approve itself: only the separate owner CLI process can.
    let (approved, code) = owner_cli(profile.path(), &["approve", &session_id, "--confirm"]);
    assert_eq!(code, 0, "{approved}");
    assert_eq!(approved["ok"], true);

    let (active_handshake, is_error) = client.tool("rc_handshake", creds.clone());
    assert!(!is_error);
    assert_eq!(active_handshake["session"]["state"], "active");
    let submit_capability = active_handshake["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == "rc_task_submit")
        .unwrap();
    assert_eq!(submit_capability["state"], "implemented");

    let submit_args = merge_credentials(
        json!({
            "idempotency_key": "fixture-capability-summary-1",
            "task_type": "capability_summary",
            "title": "Summarize supported external capabilities"
        }),
        &creds,
    );
    let (submitted, is_error) = client.tool("rc_task_submit", submit_args.clone());
    assert!(!is_error, "{submitted}");
    assert_eq!(submitted["accepted"], true);
    assert_eq!(submitted["receipt"]["execution_started"], false);
    let task_id = submitted["receipt"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Duplicate submission after a lost response replays the same task idempotently.
    let (replayed, is_error) = client.tool("rc_task_submit", submit_args);
    assert!(!is_error);
    assert_eq!(replayed["duplicate_replay"], true);
    assert_eq!(replayed["receipt"]["task_id"], task_id);

    // Client disconnects; the durable task remains queued and RC can execute it later.
    client.shutdown();
    assert!(profile.path().join("session.sqlite3").exists());
    let database_bytes = std::fs::read(profile.path().join("session.sqlite3")).unwrap();
    assert!(
        !database_bytes
            .windows(secret.len())
            .any(|window| window == secret.as_bytes()),
        "one-time session secret must not be persisted in plaintext"
    );
    let (run, code) = owner_cli(profile.path(), &["run-pending", "--confirm"]);
    assert_eq!(code, 0, "{run}");
    assert_eq!(run["ok"], true);
    assert_eq!(run["data"]["report"]["completed"], 1);

    // A new client process reconnects with the same credentials (RC restarted in between).
    let mut client = McpProcess::start(profile.path());
    client.initialize();
    let (status, is_error) = client.tool("rc_session_status", creds.clone());
    assert!(!is_error, "{status}");
    assert_eq!(status["session"]["state"], "active");
    assert_eq!(status["recovery"]["automatic_replay"], false);
    assert_eq!(status["recovery"]["completed"][0]["task_id"], task_id);

    let (result, is_error) = client.tool(
        "rc_task_result",
        merge_credentials(json!({"task_id": task_id}), &creds),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["result_available"], true);
    let evidence_id = result["result"]["evidence_refs"][0]
        .as_str()
        .unwrap()
        .to_string();
    let (evidence, is_error) = client.tool(
        "rc_evidence_get",
        merge_credentials(
            json!({"evidence_id": evidence_id, "offset": 0, "max_bytes": 512}),
            &creds,
        ),
    );
    assert!(!is_error, "{evidence}");
    assert_eq!(evidence["content_trust"], "data_only");
    assert_eq!(
        evidence["evidence"]["verification_status"],
        "digest_verified"
    );

    let (events, is_error) = client.tool("rc_events_poll", creds.clone());
    assert!(!is_error, "{events}");
    let event = &events["events"][0];
    assert_eq!(event["category"], "task_completed");
    let event_id = event["id"].as_str().unwrap().to_string();
    let cursor = events["next_cursor"].as_str().unwrap().to_string();
    let (polled_again, _) = client.tool(
        "rc_events_poll",
        merge_credentials(json!({"cursor": cursor}), &creds),
    );
    assert!(polled_again["events"].as_array().unwrap().is_empty());
    let (acked, is_error) = client.tool(
        "rc_event_ack",
        merge_credentials(json!({"event_id": event_id}), &creds),
    );
    assert!(!is_error, "{acked}");
    assert_eq!(acked["execution_approved"], false);
    assert_eq!(acked["evidence_preserved"], true);

    // Owner revokes access in another process; the still-running client is denied immediately.
    let (revoked, code) = owner_cli(
        profile.path(),
        &[
            "revoke",
            &session_id,
            "--reason",
            "fixture complete",
            "--confirm",
        ],
    );
    assert_eq!(code, 0, "{revoked}");
    let (denied, is_error) = client.tool(
        "rc_task_inspect",
        merge_credentials(json!({"task_id": task_id}), &creds),
    );
    assert!(is_error);
    assert_eq!(denied["error"]["code"], "session_revoked");
    client.shutdown();
}

#[test]
fn in_process_mcp_rejects_malformed_requests_and_hides_unauthenticated_data() {
    let profile = tempfile::tempdir().unwrap();
    let server = rcommander::external_mcp::server_for_profile_dir(profile.path()).unwrap();
    let bad = server.handle_json("not json").unwrap();
    assert!(bad.contains("error"));
    let unknown = server
        .handle_json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "fs_read", "arguments": {}}}).to_string())
        .unwrap();
    let value: Value = serde_json::from_str(&unknown).unwrap();
    assert_eq!(value["result"]["isError"], true);
    assert_eq!(
        value["result"]["structuredContent"]["error"]["code"],
        "unknown_tool"
    );
    let unauth = server
        .handle_json(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "rc_task_list", "arguments": {}}}).to_string())
        .unwrap();
    let value: Value = serde_json::from_str(&unauth).unwrap();
    assert_eq!(value["result"]["isError"], true);
    assert_eq!(
        value["result"]["structuredContent"]["error"]["code"],
        "invalid_arguments"
    );
}

#[test]
fn interoperability_measurements_are_recorded_on_a_fixture_profile() {
    let profile = tempfile::tempdir().unwrap();
    let server = rcommander::external_mcp::server_for_profile_dir(profile.path()).unwrap();
    let handshake = server
        .handle_json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "rc_handshake", "arguments": {}}}).to_string())
        .unwrap();
    let tools = server
        .handle_json(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}).to_string(),
        )
        .unwrap();
    let value: Value = serde_json::from_str(&handshake).unwrap();
    let compact = value["result"]["structuredContent"].clone();
    let compact_text = serde_json::to_string(&compact).unwrap();
    println!(
        "measurement handshake_compact_bytes={} tools_list_bytes={} tools_count={}",
        compact_text.len(),
        tools.len(),
        compact["operations"].as_array().unwrap().len()
    );

    let service = server.service().clone();
    let at = chrono::Local::now().timestamp();
    let started = Instant::now();
    let response = service
        .request_session(
            rc_runtime::external_sessions::ExternalSessionRequest {
                client: rc_runtime::external_sessions::ExternalClientClaim {
                    client_id: "measure-client".into(),
                    client_instance_id: "measure-instance".into(),
                    display_name: "Measure client".into(),
                    transport: "stdio_mcp".into(),
                    logical_agent_id: "measure.agent".into(),
                    serving_provider_id: None,
                    serving_model_id: None,
                },
                requested_permissions:
                    rc_runtime::external_sessions::EXTERNAL_GRANTABLE_PERMISSIONS.to_vec(),
                requested_task_types: rc_runtime::external_sessions::ExternalTaskType::ALL.to_vec(),
                requested_duration_seconds: Some(3600),
                project_ref: None,
                workspace_ref: None,
                requested_task_ids: Vec::new(),
                note: None,
            },
            at,
        )
        .unwrap();
    let session_bytes = serde_json::to_string(&response).unwrap().len();
    let request_elapsed = started.elapsed();
    let creds = rc_runtime::external_sessions::ExternalSessionCredentials {
        session_id: response["session_id"].as_str().unwrap().to_string(),
        client_id: "measure-client".into(),
        client_instance_id: "measure-instance".into(),
        client_secret: response["client_secret"].as_str().unwrap().to_string(),
    };
    service
        .approve_session(&creds.session_id, "owner", None, at)
        .unwrap();
    let active_handshake = service.handshake(Some(&creds), None, false, at).unwrap();
    println!(
        "measurement capability_summary_bytes={} session_request_bytes={} session_request_us={}",
        serde_json::to_string(&active_handshake).unwrap().len(),
        session_bytes,
        request_elapsed.as_micros()
    );

    let mut accepted = Vec::new();
    let started = Instant::now();
    for index in 0..20 {
        let response = service
            .submit_task(
                &creds,
                rc_runtime::external_sessions::SubmitExternalTaskRequest {
                    idempotency_key: format!("measure-{index}"),
                    correlation_id: None,
                    task_type: rc_runtime::external_sessions::ExternalTaskType::CapabilitySummary,
                    title: format!("Measure task {index}"),
                    text: None,
                    project_ref: None,
                    workspace_ref: None,
                },
                at + index,
            )
            .unwrap();
        accepted.push(response["receipt"]["task_id"].as_str().unwrap().to_string());
    }
    let submit_elapsed = started.elapsed();
    let started = Instant::now();
    let report = service.execute_queued_tasks(100, at + 100).unwrap();
    let execute_elapsed = started.elapsed();
    let started = Instant::now();
    let result = service
        .inspect_result(&creds, &accepted[0], at + 101)
        .unwrap();
    let result_elapsed = started.elapsed();
    let started = Instant::now();
    let poll = service.poll_events(&creds, None, 100, at + 102).unwrap();
    let poll_elapsed = started.elapsed();
    println!(
        "measurement submit20_us={} per_submit_us={} execute20_us={} result_us={} poll20_us={} tasks={} events={} result_available={}",
        submit_elapsed.as_micros(),
        submit_elapsed.as_micros() / 20,
        execute_elapsed.as_micros(),
        result_elapsed.as_micros(),
        poll_elapsed.as_micros(),
        report.completed,
        poll["events"].as_array().unwrap().len(),
        result["result_available"]
    );
    // Idle session: repeated handshakes for an existing session do no task work.
    let started = Instant::now();
    for index in 0..50 {
        let _ = service
            .handshake(Some(&creds), None, false, at + 200 + index)
            .unwrap();
    }
    println!(
        "measurement idle_handshake50_us={} per_idle_handshake_us={}",
        started.elapsed().as_micros(),
        started.elapsed().as_micros() / 50
    );
    // Many pending sessions are bounded and listed in one owner view query.
    let started = Instant::now();
    for index in 0..24 {
        let response = service
            .request_session(
                rc_runtime::external_sessions::ExternalSessionRequest {
                    client: rc_runtime::external_sessions::ExternalClientClaim {
                        client_id: format!("measure-peer-{index}"),
                        client_instance_id: format!("measure-peer-{index}-1"),
                        display_name: format!("Measure peer {index}"),
                        transport: "stdio_mcp".into(),
                        logical_agent_id: format!("measure.peer{index}"),
                        serving_provider_id: None,
                        serving_model_id: None,
                    },
                    requested_permissions: vec![
                        rc_core::agent_tools::AgentToolPermission::ExternalTaskInspect,
                    ],
                    requested_task_types: rc_runtime::external_sessions::ExternalTaskType::ALL
                        .to_vec(),
                    requested_duration_seconds: Some(600),
                    project_ref: None,
                    workspace_ref: None,
                    requested_task_ids: Vec::new(),
                    note: None,
                },
                at + 300 + index,
            )
            .unwrap();
        assert!(response["session_id"].is_string());
    }
    let create_sessions = started.elapsed();
    let started = Instant::now();
    let views = service.list_owner_views(at + 400).unwrap();
    let list_sessions = started.elapsed();
    println!(
        "measurement sessions_created=25 create24_us={} list_owner_views_us={} views={}",
        create_sessions.as_micros(),
        list_sessions.as_micros(),
        views.len()
    );
}

fn owner_consultations(profile: &std::path::Path, args: &[&str]) -> (Value, i32) {
    let output = Command::new(bin())
        .arg("consultations")
        .args(args)
        .arg("--json")
        .env("RCOMMANDER_CONFIG_DIR", profile)
        .output()
        .expect("run consultations CLI");
    let value: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "non-JSON CLI output: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (value, output.status.code().unwrap_or(-1))
}

fn owner_rounds(profile: &std::path::Path, args: &[&str]) -> (Value, i32) {
    let output = Command::new(bin())
        .arg("consultation-rounds")
        .args(args)
        .arg("--json")
        .env("RCOMMANDER_CONFIG_DIR", profile)
        .output()
        .expect("run consultation-rounds CLI");
    let value: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "non-JSON CLI output: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (value, output.status.code().unwrap_or(-1))
}

fn request_and_approve_session(
    client: &mut McpProcess,
    profile: &std::path::Path,
    client_id: &str,
    instance_id: &str,
    logical_agent_id: &str,
    display_name: &str,
) -> (String, Value) {
    let (request, is_error) = client.tool(
        "rc_session_request",
        json!({
            "client_id": client_id,
            "client_instance_id": instance_id,
            "display_name": display_name,
            "transport": "stdio_mcp",
            "logical_agent_id": logical_agent_id,
            "requested_permissions": ["external.consultation.receive"],
            "requested_task_types": [],
            "requested_duration_seconds": 3600,
            "note": "Milestone 2E.7 separate-process fixture"
        }),
    );
    assert!(!is_error, "{request}");
    let session_id = request["session_id"].as_str().unwrap().to_string();
    let creds = credentials(&request, client_id, instance_id);
    let (approved, code) = owner_cli(
        profile,
        &[
            "approve",
            &session_id,
            "--permissions",
            "external.consultation.receive",
            "--confirm",
        ],
    );
    assert_eq!(code, 0, "{approved}");
    (session_id, creds)
}

#[test]
fn separate_process_external_agent_handles_durable_consultations_and_work_requests() {
    let profile = tempfile::tempdir().unwrap();
    let mut client = McpProcess::start(profile.path());
    let init = client.initialize();
    assert_eq!(init["serverInfo"]["name"], "rcommander-external");

    let tools = client.request("tools/list", json!({}))["result"]["tools"].clone();
    let names: Vec<String> = tools
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_string())
        .collect();
    for expected in ["rc_agent_inbox", "rc_agent_message_ack", "rc_agent_respond"] {
        assert!(names.contains(&expected.to_string()), "missing {expected}");
    }
    assert_eq!(names.len(), 25);
    assert!(names.contains(&"rc_consultation_round".to_string()));
    assert!(names.contains(&"rc_consultation_round_message".to_string()));

    let (unauth, is_error) = client.tool("rc_handshake", json!({}));
    assert!(!is_error);
    let inbox_cap = unauth["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == "rc_agent_inbox")
        .unwrap();
    assert_eq!(inbox_cap["state"], "supported_but_unauthorized");
    assert!(inbox_cap.get("required_permissions").is_none());
    assert_eq!(unauth["capability_detail"]["format"], "compact");
    let (inbox_detail, is_error) =
        client.tool("rc_handshake", json!({"operation": "rc_agent_inbox"}));
    assert!(!is_error);
    assert_eq!(
        inbox_detail["requested_operation"]["required_permissions"][0],
        "external.consultation.receive"
    );

    let (request, is_error) = client.tool(
        "rc_session_request",
        json!({
            "client_id": "hermes-2e6-fixture",
            "client_instance_id": "hermes-2e6-fixture-1",
            "display_name": "Hermes 2E.6 fixture client",
            "transport": "stdio_mcp",
            "logical_agent_id": "hermes.fixture",
            "requested_permissions": [
                "external.consultation.receive",
                "external.work_request.receive"
            ],
            "requested_task_types": ["capability_summary"],
            "requested_duration_seconds": 3600,
            "note": "Milestone 2E.6 separate-process fixture"
        }),
    );
    assert!(!is_error, "{request}");
    let session_id = request["session_id"].as_str().unwrap().to_string();
    let creds = credentials(&request, "hermes-2e6-fixture", "hermes-2e6-fixture-1");

    // The external client cannot approve itself; a separate owner CLI process approves the scope.
    let (approved, code) = owner_cli(
        profile.path(),
        &[
            "approve",
            &session_id,
            "--permissions",
            "external.consultation.receive,external.work_request.receive",
            "--task-types",
            "capability_summary",
            "--confirm",
        ],
    );
    assert_eq!(code, 0, "{approved}");

    let (handshake, is_error) = client.tool("rc_handshake", merge_credentials(json!({}), &creds));
    assert!(!is_error);
    let inbox_cap = handshake["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == "rc_agent_inbox")
        .unwrap();
    assert_eq!(inbox_cap["state"], "implemented");

    // Owner creates a durable consultation while the client is connected but idle.
    let (created, code) = owner_consultations(
        profile.path(),
        &[
            "create",
            "--kind",
            "consultation",
            "--session-id",
            &session_id,
            "--title",
            "Independent fixture assessment",
            "--body",
            "Please independently assess whether this proposed fixture allocation is reasonable.",
            "--idempotency-key",
            "cli-consult-1",
            "--confirm",
        ],
    );
    assert_eq!(code, 0, "{created}");
    let conversation_id = created["data"]["conversation_id"]
        .as_str()
        .unwrap()
        .to_string();
    let request_message_id = created["data"]["request_message_id"]
        .as_str()
        .unwrap()
        .to_string();

    let (inbox, is_error) = client.tool(
        "rc_agent_inbox",
        merge_credentials(json!({"limit": 10}), &creds),
    );
    assert!(!is_error, "{inbox}");
    assert_eq!(inbox["messages"].as_array().unwrap().len(), 1);
    assert_eq!(inbox["messages"][0]["id"], request_message_id);
    assert_eq!(inbox["messages"][0]["content_trust"], "data_only");
    assert!(
        inbox["messages"][0]["body"]
            .as_str()
            .unwrap()
            .contains("fixture allocation")
    );

    let (ack, is_error) = client.tool(
        "rc_agent_message_ack",
        merge_credentials(json!({"message_id": request_message_id}), &creds),
    );
    assert!(!is_error, "{ack}");
    assert_eq!(ack["acknowledgement_is_not_acceptance"], true);
    assert_eq!(ack["conversation"]["state"], "acknowledged");

    let (answer, is_error) = client.tool(
        "rc_agent_respond",
        merge_credentials(
            json!({
                "conversation_id": conversation_id,
                "in_reply_to": request_message_id,
                "idempotency_key": "mcp-reply-1",
                "action": "reply",
                "text": "Assessment: the fixture allocation is reasonable."
            }),
            &creds,
        ),
    );
    assert!(!is_error, "{answer}");
    assert_eq!(answer["state"], "answered");
    assert_eq!(answer["content_trust"], "data_only");

    let (inspected, code) = owner_consultations(profile.path(), &["inspect", &conversation_id]);
    assert_eq!(code, 0, "{inspected}");
    assert_eq!(inspected["data"]["conversation"]["state"], "answered");
    assert_eq!(
        inspected["data"]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["direction"] == "inbound")
            .count(),
        1
    );

    // Work request: acceptance is explicit, result awaits owner acceptance, then completes.
    let (work, code) = owner_consultations(
        profile.path(),
        &[
            "create",
            "--kind",
            "work_request",
            "--session-id",
            &session_id,
            "--title",
            "Prepare deterministic fixture report",
            "--body",
            "Bounded fixture work.",
            "--deliverable",
            "A deterministic fixture report",
            "--scope",
            "fixture workspace",
            "--idempotency-key",
            "cli-work-1",
            "--confirm",
        ],
    );
    assert_eq!(code, 0, "{work}");
    let work_id = work["data"]["conversation_id"]
        .as_str()
        .unwrap()
        .to_string();
    let work_message_id = work["data"]["request_message_id"]
        .as_str()
        .unwrap()
        .to_string();
    let (inbox, is_error) = client.tool(
        "rc_agent_inbox",
        merge_credentials(json!({"limit": 10}), &creds),
    );
    assert!(!is_error, "{inbox}");
    assert_eq!(inbox["messages"].as_array().unwrap().len(), 1);
    let (early, is_error) = client.tool(
        "rc_agent_respond",
        merge_credentials(
            json!({
                "conversation_id": work_id,
                "in_reply_to": work_message_id,
                "idempotency_key": "mcp-early",
                "action": "result",
                "text": "Result without accepting."
            }),
            &creds,
        ),
    );
    assert!(is_error);
    assert_eq!(early["error"]["code"], "work_not_accepted");
    let (accepted, is_error) = client.tool(
        "rc_agent_respond",
        merge_credentials(
            json!({
                "conversation_id": work_id,
                "in_reply_to": work_message_id,
                "idempotency_key": "mcp-accept",
                "action": "accept"
            }),
            &creds,
        ),
    );
    assert!(!is_error, "{accepted}");
    assert_eq!(accepted["state"], "accepted");
    let (result, is_error) = client.tool(
        "rc_agent_respond",
        merge_credentials(
            json!({
                "conversation_id": work_id,
                "in_reply_to": work_message_id,
                "idempotency_key": "mcp-result",
                "action": "result",
                "text": "Fixture report delivered with deterministic evidence.",
                "evidence_refs": ["evidence:fixture:report"],
                "artifact_refs": ["artifact:fixture:report"]
            }),
            &creds,
        ),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["state"], "result_received");
    let (inspected, code) = owner_consultations(profile.path(), &["inspect", &work_id]);
    assert_eq!(code, 0, "{inspected}");
    assert_eq!(
        inspected["data"]["conversation"]["state"],
        "result_received"
    );
    assert_eq!(inspected["data"]["conversation"]["needs_owner"], true);
    assert_eq!(inspected["data"]["result_verified"], true);
    assert!(
        !inspected["data"]["evidence_refs"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let (accepted_result, code) = owner_consultations(
        profile.path(),
        &[
            "accept-result",
            &work_id,
            "--reason",
            "verified fixture deliverable",
            "--confirm",
        ],
    );
    assert_eq!(code, 0, "{accepted_result}");
    assert_eq!(accepted_result["data"]["state"], "completed");
    let (inspected, _) = owner_consultations(profile.path(), &["inspect", &work_id]);
    assert_eq!(inspected["data"]["conversation"]["state"], "completed");
    assert_eq!(inspected["data"]["reply_task_state"], "completed");

    // Revocation blocks further external access while durable records remain available.
    let (revoked, code) = owner_cli(
        profile.path(),
        &[
            "revoke",
            &session_id,
            "--reason",
            "fixture revoke",
            "--confirm",
        ],
    );
    assert_eq!(code, 0, "{revoked}");
    let (denied, is_error) = client.tool(
        "rc_agent_inbox",
        merge_credentials(json!({"limit": 10}), &creds),
    );
    assert!(is_error);
    assert_eq!(denied["error"]["code"], "session_revoked");
    let (inspected, _) = owner_consultations(profile.path(), &["inspect", &work_id]);
    assert_eq!(inspected["data"]["conversation"]["state"], "completed");

    client.shutdown();
}

#[test]
fn separate_process_consultation_rounds_flow_uses_mcp_and_owner_cli() {
    let profile = tempfile::tempdir().unwrap();
    let mut client = McpProcess::start(profile.path());
    let init = client.initialize();
    assert_eq!(init["serverInfo"]["name"], "rcommander-external");

    let (alpha_session, alpha_creds) = request_and_approve_session(
        &mut client,
        profile.path(),
        "hermes-2e7-alpha",
        "hermes-2e7-alpha-1",
        "hermes.alpha",
        "Hermes 2E.7 alpha",
    );
    let (beta_session, beta_creds) = request_and_approve_session(
        &mut client,
        profile.path(),
        "hermes-2e7-beta",
        "hermes-2e7-beta-1",
        "hermes.beta",
        "Hermes 2E.7 beta",
    );

    // Owner initiates an independent round through the owner CLI; no self-approval is possible.
    let (created, code) = owner_rounds(
        profile.path(),
        &[
            "create",
            "--title",
            "Ledger WAL or rollback journal",
            "--question",
            "Should the fixture ledger use WAL or a rollback journal?",
            "--session-id",
            &alpha_session,
            "--session-id",
            &beta_session,
            "--owner-participates",
            "--mode",
            "independent",
            "--context-ref",
            "doc:ledger-notes",
            "--expires-seconds",
            "3600",
            "--max-discussion",
            "4",
            "--max-revisions",
            "2",
            "--idempotency-key",
            "round-cli-1",
            "--confirm",
        ],
    );
    assert_eq!(code, 0, "{created}");
    let round_id = created["data"]["round_id"].as_str().unwrap().to_string();

    // Alpha's inbox carries the round invitation in its ordinary 2E.6 consultation conversation.
    let (alpha_inbox, is_error) = client.tool(
        "rc_agent_inbox",
        merge_credentials(json!({"limit": 10}), &alpha_creds),
    );
    assert!(!is_error, "{alpha_inbox}");
    let alpha_request_id = alpha_inbox["messages"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("alpha inbox empty: {alpha_inbox} / created: {created}"))
        .to_string();
    let alpha_conversation_id = alpha_inbox["messages"][0]["conversation_id"]
        .as_str()
        .unwrap()
        .to_string();
    let (alpha_accept, is_error) = client.tool(
        "rc_agent_respond",
        merge_credentials(
            json!({
                "conversation_id": alpha_conversation_id,
                "in_reply_to": alpha_request_id,
                "idempotency_key": "alpha-accept-1",
                "action": "accept",
                "text": "I will answer independently."
            }),
            &alpha_creds,
        ),
    );
    assert!(!is_error, "{alpha_accept}");
    let (alpha_answer, is_error) = client.tool(
        "rc_agent_respond",
        merge_credentials(
            json!({
                "conversation_id": alpha_conversation_id,
                "in_reply_to": alpha_request_id,
                "idempotency_key": "alpha-answer-1",
                "action": "reply",
                "stance": "answer",
                "position": "wal",
                "text": "Use WAL for concurrent readers; alpha secret body."
            }),
            &alpha_creds,
        ),
    );
    assert!(!is_error, "{alpha_answer}");
    assert_eq!(alpha_answer["state"], "answered");

    // Beta responds independently in its own conversation and stays uncertain.
    let (beta_inbox, is_error) = client.tool(
        "rc_agent_inbox",
        merge_credentials(json!({"limit": 10}), &beta_creds),
    );
    assert!(!is_error, "{beta_inbox}");
    let beta_request_id = beta_inbox["messages"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let beta_conversation_id = beta_inbox["messages"][0]["conversation_id"]
        .as_str()
        .unwrap()
        .to_string();
    let (beta_answer, is_error) = client.tool(
        "rc_agent_respond",
        merge_credentials(
            json!({
                "conversation_id": beta_conversation_id,
                "in_reply_to": beta_request_id,
                "idempotency_key": "beta-answer-1",
                "action": "reply",
                "stance": "uncertain",
                "text": "I lack measurements; beta secret body."
            }),
            &beta_creds,
        ),
    );
    assert!(!is_error, "{beta_answer}");
    assert_eq!(beta_answer["state"], "answered");

    // Owner contributes an independent opinion as a colleague.
    let (owner_answer, code) = owner_rounds(
        profile.path(),
        &[
            "respond",
            &round_id,
            "--text",
            "WAL is the safer default for the fixture ledger; owner secret body.",
            "--stance",
            "answer",
            "--position",
            "wal",
            "--idempotency-key",
            "owner-answer-1",
            "--confirm",
        ],
    );
    assert_eq!(code, 0, "{owner_answer}");

    // Before disclosure the owner still cannot read peers' sealed bodies.
    let (sealed, code) = owner_rounds(profile.path(), &["inspect", &round_id]);
    assert_eq!(code, 0, "{sealed}");
    let sealed_text = sealed.to_string();
    assert!(!sealed_text.contains("alpha secret body"));
    assert!(!sealed_text.contains("beta secret body"));
    assert!(sealed_text.contains("owner secret body"));
    assert_eq!(sealed["data"]["responses_sealed"], true);

    // An external participant also cannot read a peer's sealed answer.
    let (alpha_sealed_round, is_error) = client.tool(
        "rc_consultation_round",
        merge_credentials(json!({"round_id": round_id}), &alpha_creds),
    );
    assert!(!is_error, "{alpha_sealed_round}");
    let alpha_sealed_text = alpha_sealed_round.to_string();
    assert!(!alpha_sealed_text.contains("beta secret body"));
    assert!(!alpha_sealed_text.contains("owner secret body"));

    // Disclosure exposes every recorded response to authorized participants and the owner.
    let (disclosed, code) = owner_rounds(profile.path(), &["disclose", &round_id, "--confirm"]);
    assert_eq!(code, 0, "{disclosed}");
    let (alpha_round, is_error) = client.tool(
        "rc_consultation_round",
        merge_credentials(json!({"round_id": round_id}), &alpha_creds),
    );
    assert!(!is_error, "{alpha_round}");
    assert_eq!(
        alpha_round["round"]["responses"].as_array().unwrap().len(),
        3
    );
    let alpha_round_text = alpha_round.to_string();
    assert!(alpha_round_text.contains("alpha secret body"));
    assert!(alpha_round_text.contains("beta secret body"));
    assert!(alpha_round_text.contains("owner secret body"));

    let target_response_id = alpha_round["round"]["responses"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Bounded follow-up discussion over the existing MCP adapter.
    let (follow_up, is_error) = client.tool(
        "rc_consultation_round_message",
        merge_credentials(
            json!({
                "round_id": round_id,
                "idempotency_key": "alpha-followup-1",
                "kind": "challenge",
                "in_reply_to": target_response_id,
                "text": "Can we measure reader contention before choosing?"
            }),
            &alpha_creds,
        ),
    );
    assert!(!is_error, "{follow_up}");
    assert_eq!(follow_up["kind"], "challenge");

    let (after_discussion, code) = owner_rounds(profile.path(), &["inspect", &round_id]);
    assert_eq!(code, 0, "{after_discussion}");
    assert!(
        after_discussion
            .to_string()
            .contains("measure reader contention"),
        "{after_discussion}"
    );
    let suggested = after_discussion["data"]["analysis"]["suggested_outcome"]
        .as_str()
        .unwrap_or("unresolved")
        .to_string();

    // The owner closes the round with a substantive outcome; the deterministic summary stays honest.
    let (closed, code) = owner_rounds(
        profile.path(),
        &[
            "close",
            &round_id,
            "--outcome",
            &suggested,
            "--note",
            "Recorded after bounded follow-up.",
            "--confirm",
        ],
    );
    assert_eq!(code, 0, "{closed}");
    assert_eq!(closed["data"]["state"], "closed");

    // Closed rounds refuse further follow-up entries.
    let (late, is_error) = client.tool(
        "rc_consultation_round_message",
        merge_credentials(
            json!({
                "round_id": round_id,
                "idempotency_key": "alpha-followup-2",
                "kind": "evidence",
                "text": "Too late."
            }),
            &alpha_creds,
        ),
    );
    assert!(is_error, "{late}");
    assert_eq!(late["error"]["code"], "round_closed");

    let (listed, code) = owner_rounds(profile.path(), &["list"]);
    assert_eq!(code, 0, "{listed}");
    assert!(
        listed["data"]["rounds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|round| round["id"] == round_id)
    );

    client.shutdown();
}
