//! Generic OpenAI-compatible provider acceptance: declarative definition installed after the
//! binary exists, two independent connections, discovery, routing, streaming, cancellation,
//! accounting, restart, removal/disable and reinstall.
//!
//! Everything runs against a deterministic in-process HTTP fixture on loopback with isolated
//! temporary profiles. No real provider, model or owner profile is contacted or modified.

use rc_core::config::Settings;
use rc_core::generation::ReasoningControl;
use rc_core::location::Location;
use rc_core::model_catalog::{Capability, QuotaPeriod, QuotaWindow, TokenQuota};
use rc_core::provider_definition;
use rc_core::provider_plugin::ProviderPluginCatalog;
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_llm::{ChatRequest, Message, StreamControl, ToolSpec};
use rcommander::i18n::TranslatorStrings;
use rcommander::model::chat::Speaker;
use rcommander::model::{CommandOutcome, Model};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MODEL_SMALL: &str = "fixture-small";
const MODEL_ALIAS: &str = "fixture-alias";
const MODEL_SLOW: &str = "fixture-slow";
const MODEL_MALFORMED: &str = "fixture-malformed";
const MODEL_NO_USAGE: &str = "fixture-no-usage";
const EXPECTED_REPLY: &str = "FIXTURE-OK\nPříliš žluťoučký kůň";
const PROMPT_TOKENS: u64 = 12;
const ANSWER_TOKENS: u64 = 7;

#[derive(Clone, Debug)]
struct RecordedRequest {
    method: String,
    path: String,
    authorization: Option<String>,
    body: Option<String>,
}

struct FixtureState {
    requests: Mutex<Vec<RecordedRequest>>,
    require_auth: Mutex<Option<String>>,
    models_available: AtomicBool,
    reject_stream_options: AtomicBool,
    stop: AtomicBool,
}

struct FixtureServer {
    base_url: String,
    port: u16,
    state: Arc<FixtureState>,
    handle: Option<JoinHandle<()>>,
}

impl FixtureServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture listener");
        let port = listener.local_addr().expect("fixture address").port();
        listener
            .set_nonblocking(true)
            .expect("non-blocking fixture listener");
        let state = Arc::new(FixtureState {
            requests: Mutex::new(Vec::new()),
            require_auth: Mutex::new(None),
            models_available: AtomicBool::new(true),
            reject_stream_options: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        });
        let accept_state = state.clone();
        let handle = std::thread::spawn(move || {
            while !accept_state.stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let connection_state = accept_state.clone();
                        std::thread::spawn(move || {
                            let _ = handle_connection(stream, connection_state);
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        FixtureServer {
            base_url: format!("http://127.0.0.1:{port}/v1"),
            port,
            state,
            handle: Some(handle),
        }
    }

    fn require_auth(&self, key: &str) {
        *self.state.require_auth.lock().unwrap() = Some(key.to_string());
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.state.requests.lock().unwrap().clone()
    }

    fn request_count(&self, method: &str, path: &str) -> usize {
        self.requests()
            .iter()
            .filter(|request| request.method == method && request.path == path)
            .count()
    }

    fn chat_requests_for(&self, model: &str) -> usize {
        self.requests()
            .iter()
            .filter(|request| {
                request.path == "/v1/chat/completions"
                    && request
                        .body
                        .as_deref()
                        .and_then(|body| serde_json::from_str::<Value>(body).ok())
                        .and_then(|body| body["model"].as_str().map(str::to_string))
                        .as_deref()
                        == Some(model)
            })
            .count()
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_connection(mut stream: TcpStream, state: Arc<FixtureState>) -> std::io::Result<()> {
    // Accepted sockets inherit the non-blocking listener mode on Windows. Restore blocking
    // reads before parsing the request; otherwise read_line can return WouldBlock and the
    // handler drops the socket, which the client reports as an invalid/reset HTTP response.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut headers: Vec<(String, String)> = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    let length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body_bytes = vec![0u8; length];
    if length > 0 {
        reader.read_exact(&mut body_bytes)?;
    }
    let body = String::from_utf8_lossy(&body_bytes).to_string();
    let authorization = headers
        .iter()
        .find(|(name, _)| name == "authorization")
        .map(|(_, value)| value.clone());
    state.requests.lock().unwrap().push(RecordedRequest {
        method: method.clone(),
        path: path.clone(),
        authorization: authorization.clone(),
        body: if body.is_empty() {
            None
        } else {
            Some(body.clone())
        },
    });

    if path == "/redirect/v1/models" {
        let response = String::from(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1/v1/models\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return stream
            .write_all(response.as_bytes())
            .and_then(|()| stream.flush());
    }

    let expected_auth = state.require_auth.lock().unwrap().clone();
    if let Some(expected) = expected_auth
        && authorization.as_deref() != Some(format!("Bearer {expected}").as_str())
    {
        return write_json_response(
            &mut stream,
            401,
            &json!({"error": {"message": "invalid api key"}}),
        );
    }

    if method == "GET" && path == "/v1/models" {
        if !state.models_available.load(Ordering::Relaxed) {
            return write_json_response(
                &mut stream,
                404,
                &json!({"error": {"message": "model listing disabled"}}),
            );
        }
        return write_json_response(
            &mut stream,
            200,
            &json!({
                "object": "list",
                "data": [
                    {"id": MODEL_SMALL, "object": "model", "context_length": 8192},
                    {"id": MODEL_ALIAS, "object": "model"},
                    {"id": MODEL_SLOW, "object": "model"},
                    {"id": MODEL_NO_USAGE, "object": "model"},
                ]
            }),
        );
    }

    if method == "POST" && path == "/v1/chat/completions" {
        let parsed: Value = match serde_json::from_str(&body) {
            Ok(value) => value,
            Err(_) => {
                return write_json_response(
                    &mut stream,
                    400,
                    &json!({"error": {"message": "request is not JSON"}}),
                );
            }
        };
        let model = parsed["model"].as_str().unwrap_or("");
        let stream_requested = parsed["stream"].as_bool().unwrap_or(false);
        let include_usage = parsed["stream_options"]["include_usage"]
            .as_bool()
            .unwrap_or(false);
        if stream_requested && include_usage && state.reject_stream_options.load(Ordering::Relaxed)
        {
            return write_json_response(
                &mut stream,
                400,
                &json!({"error": {"message": "unknown request field: stream_options"}}),
            );
        }
        if model == "fixture-error" {
            return write_json_response(
                &mut stream,
                503,
                &json!({"error": {"message": "fixture backend unavailable"}}),
            );
        }
        if model == MODEL_MALFORMED {
            if stream_requested {
                let body = "data: {not valid json}\n\ndata: [DONE]\n\n";
                return write_body_response(&mut stream, 200, "text/event-stream", body);
            }
            return write_body_response(&mut stream, 200, "application/json", "not json");
        }
        let content = match model {
            MODEL_SMALL => EXPECTED_REPLY,
            MODEL_ALIAS => "FIXTURE-ALIAS-OK",
            MODEL_NO_USAGE => "FIXTURE-NO-USAGE-OK",
            MODEL_SLOW => "FIXTURE-SLOW-OK",
            other => {
                return write_json_response(
                    &mut stream,
                    404,
                    &json!({"error": {"message": format!("model not found: {other}")}}),
                );
            }
        };
        let reported_model = "fixture-server-reported-alias";
        if !stream_requested {
            let mut response = json!({
                "id": "chatcmpl-fixture",
                "object": "chat.completion",
                "model": reported_model,
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": content},
                    "finish_reason": "stop"
                }],
            });
            if model != MODEL_NO_USAGE {
                response["usage"] = json!({
                    "prompt_tokens": PROMPT_TOKENS,
                    "completion_tokens": ANSWER_TOKENS,
                    "total_tokens": PROMPT_TOKENS + ANSWER_TOKENS
                });
            }
            return write_json_response(&mut stream, 200, &response);
        }
        let send_usage = model != MODEL_NO_USAGE;
        if model == MODEL_SLOW {
            let mut records = vec![
                "data: {\"id\":\"chatcmpl-slow\",\"object\":\"chat.completion.chunk\",\"model\":\"fixture-server-reported-alias\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}]}\n\n".to_string(),
            ];
            for index in 0..40 {
                records.push(format!(
                    "data: {{\"id\":\"chatcmpl-slow\",\"object\":\"chat.completion.chunk\",\"model\":\"fixture-server-reported-alias\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"tick{index} \"}}}}]}}\n\n"
                ));
            }
            records.push("data: {\"id\":\"chatcmpl-slow\",\"object\":\"chat.completion.chunk\",\"model\":\"fixture-server-reported-alias\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".to_string());
            let total: usize = records.iter().map(String::len).sum();
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(headers.as_bytes())?;
            stream.flush()?;
            for record in records {
                if stream.write_all(record.as_bytes()).is_err() || stream.flush().is_err() {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(60));
            }
            return Ok(());
        }
        let mut sse = String::new();
        let push_chunk = |sse: &mut String, chunk: Value| {
            sse.push_str("data: ");
            sse.push_str(&chunk.to_string());
            sse.push_str("\n\n");
        };
        push_chunk(
            &mut sse,
            json!({
                "id": "chatcmpl-fixture",
                "object": "chat.completion.chunk",
                "model": reported_model,
                "choices": [{"index": 0, "delta": {"role": "assistant", "content": ""}}]
            }),
        );
        for piece in content.split_inclusive('\n') {
            push_chunk(
                &mut sse,
                json!({
                    "id": "chatcmpl-fixture",
                    "object": "chat.completion.chunk",
                    "model": reported_model,
                    "choices": [{"index": 0, "delta": {"content": piece}}]
                }),
            );
        }
        push_chunk(
            &mut sse,
            json!({
                "id": "chatcmpl-fixture",
                "object": "chat.completion.chunk",
                "model": reported_model,
                "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
            }),
        );
        if send_usage {
            push_chunk(
                &mut sse,
                json!({
                    "id": "chatcmpl-fixture",
                    "object": "chat.completion.chunk",
                    "model": reported_model,
                    "choices": [],
                    "usage": {
                        "prompt_tokens": PROMPT_TOKENS,
                        "completion_tokens": ANSWER_TOKENS,
                        "total_tokens": PROMPT_TOKENS + ANSWER_TOKENS
                    }
                }),
            );
        }
        sse.push_str("data: [DONE]\n\n");
        return write_body_response(&mut stream, 200, "text/event-stream", &sse);
    }

    write_json_response(
        &mut stream,
        404,
        &json!({"error": {"message": "not found"}}),
    )
}

fn write_json_response(stream: &mut TcpStream, status: u16, value: &Value) -> std::io::Result<()> {
    let body = value.to_string();
    write_body_response(stream, status, "application/json", &body)
}

fn write_body_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        302 => "Found",
        401 => "Unauthorized",
        400 => "Bad Request",
        404 => "Not Found",
        503 => "Service Unavailable",
        _ => "Status",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}

fn definition_json(base_url: &str, requires_auth: bool, static_model: Option<&str>) -> Value {
    if let Some(static_model) = static_model {
        json!({
            "name": "fixture-static",
            "engine": "openai",
            "display_name": "Fixture Static",
            "description": "Fixture provider without model discovery",
            "base_url": base_url,
            "requires_auth": requires_auth,
            "supports_streaming": true,
            "dynamic_models": false,
            "timeout_seconds": 5,
            "models": [{"name": static_model, "context_limit": 4096}],
            "setup": {"docs_url": "https://example.test/fixture"}
        })
    } else {
        json!({
            "name": "fixture-generic",
            "engine": "openai",
            "display_name": "Fixture Generic",
            "description": "Fixture OpenAI-compatible provider",
            "base_url": base_url,
            "requires_auth": requires_auth,
            "supports_streaming": true,
            "dynamic_models": true,
            "timeout_seconds": 5,
            "setup": {"docs_url": "https://example.test/fixture"}
        })
    }
}

fn install_definition(profile: &Path, file_name: &str, value: &Value) {
    let directory = profile.join("providers");
    std::fs::create_dir_all(&directory).expect("create profile providers directory");
    std::fs::write(
        directory.join(file_name),
        serde_json::to_string_pretty(value).expect("serialize definition"),
    )
    .expect("write definition file");
}

fn boot(profile: &Path, workspace: &Path, settings: Settings) -> Model {
    let locale_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let strings = TranslatorStrings::discover(&locale_dir, "en");
    Model::boot_in_profile(
        profile,
        settings,
        Box::new(strings),
        Location::local(workspace),
        Location::local(workspace),
    )
}

fn wait_until(mut condition: impl FnMut() -> bool, seconds: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    condition()
}

fn last_answer(model: &mut Model) -> String {
    model
        .chat()
        .lines
        .iter()
        .rev()
        .find(|line| line.speaker == Speaker::Model && !line.streaming)
        .map(|line| line.text.clone())
        .unwrap_or_default()
}

fn send_chat(model: &mut Model, prompt: &str) -> String {
    model.chat_session.input = prompt.to_string();
    let outcome = model.chat_send();
    assert_eq!(
        outcome,
        CommandOutcome::Ok,
        "chat send failed: status={} error={:?}",
        model.status,
        model.last_error
    );
    assert!(
        wait_until(
            || {
                model.poll_chat();
                !model.chat_is_running()
            },
            20
        ),
        "chat turn did not finish: status={} error={:?}",
        model.status,
        model.last_error
    );
    last_answer(model)
}

fn discovered_profile(model: &Model, connection_id: &str, provider_model: &str) -> String {
    model
        .settings
        .agent
        .model_catalog
        .models
        .iter()
        .find(|profile| {
            profile.connection_id == connection_id && profile.model_id == provider_model
        })
        .unwrap_or_else(|| {
            panic!(
                "model {provider_model} not discovered for {connection_id}: {:?}",
                model.settings.agent.model_catalog.models
            )
        })
        .id
        .clone()
}

fn add_definition_live(
    model: &mut Model,
    definition: &rc_core::provider_definition::ProviderDefinition,
) -> Result<ProviderConnection, String> {
    let mut catalogue = std::mem::take(&mut model.settings.agent.model_catalog);
    let result = model.add_definition_connection(&mut catalogue, definition);
    model.settings.agent.model_catalog = catalogue;
    result
}

fn add_manual_live(
    model: &mut Model,
    connection_id: &str,
    model_id: &str,
    enabled: bool,
) -> Result<String, String> {
    let mut catalogue = std::mem::take(&mut model.settings.agent.model_catalog);
    let result = model.add_manual_model_to(&mut catalogue, connection_id, model_id, enabled);
    model.settings.agent.model_catalog = catalogue;
    result
}

fn edit_catalogue_live(
    model: &mut Model,
    edit: impl FnOnce(&mut rc_core::model_catalog::ModelCatalog),
) -> Result<(), String> {
    let mut catalogue = std::mem::take(&mut model.settings.agent.model_catalog);
    let result = model.edit_catalogue(&mut catalogue, edit);
    model.settings.agent.model_catalog = catalogue;
    result
}

fn set_model_quotas_live(model: &mut Model, model_id: &str, text: &str) -> Result<(), String> {
    let mut catalogue = std::mem::take(&mut model.settings.agent.model_catalog);
    let result = model.set_model_quotas(&mut catalogue, model_id, text);
    model.settings.agent.model_catalog = catalogue;
    result
}

#[test]
fn a_declarative_provider_installed_after_build_works_end_to_end() {
    let server_one = FixtureServer::start();
    let server_two = FixtureServer::start();
    server_one.require_auth("fixture-key-one");
    server_two.require_auth("fixture-key-two");

    let profile_dir = tempfile::tempdir().expect("profile dir");
    let workspace = tempfile::tempdir().expect("workspace");
    let profile = profile_dir.path();

    let mut settings = Settings {
        language: "en".into(),
        ..Settings::default()
    };
    // The owner authorizes requests to generic endpoints for this fixture run. A loopback
    // generic server is still Unknown locality, so this is the explicit privacy decision.
    settings.agent.allow_remote_models = true;
    let mut model = boot(profile, workspace.path(), settings);
    model
        .unlock_secrets("fixture-passphrase")
        .expect("create isolated encrypted credential store");
    assert!(
        ProviderPluginCatalog::discover_in(&model.plugin_dir())
            .for_definition("openai-compatible")
            .is_empty(),
        "no provider-specific management plugin is installed for this acceptance"
    );

    // C/E: install the declarative definition after the binary already exists and discover it.
    install_definition(
        profile,
        "fixture-generic.json",
        &definition_json(&server_one.base_url, true, None),
    );
    let catalog = model.provider_definitions();
    let loaded = catalog
        .find("fixture-generic")
        .expect("definition discovered from the profile")
        .clone();
    assert!(!loaded.bundled);
    assert_eq!(
        loaded.definition.provider_kind(),
        Some(ProviderKind::OpenAiCompatible)
    );
    assert_eq!(
        model.definition_availability("fixture-generic"),
        rcommander::model::routing::DefinitionAvailability::Available
    );

    // F: two independent instances of the same provider definition, different endpoints/accounts.
    let first = add_definition_live(&mut model, &loaded.definition)
        .expect("first connection from definition");
    assert_eq!(first.kind, ProviderKind::OpenAiCompatible);
    assert_eq!(first.definition_id.as_deref(), Some("fixture-generic"));
    assert_eq!(first.display_name.as_deref(), Some("Fixture Generic"));
    assert!(first.requires_auth == Some(true));
    assert_eq!(first.base_url, server_one.base_url);
    let mut second = add_definition_live(&mut model, &loaded.definition)
        .expect("second connection from the same definition");
    assert_ne!(second.id, first.id, "the second instance gets its own id");
    second.base_url = server_two.base_url.clone();
    second.display_name = Some("Fixture Two".into());
    second.account = Some("work".into());
    {
        let slot = model
            .settings
            .agent
            .model_catalog
            .connections
            .iter_mut()
            .find(|connection| connection.id == second.id)
            .expect("second connection present");
        *slot = second.clone();
    }
    let second_id = second.id.clone();
    let first_id = first.id.clone();

    // Credentials go through the existing encrypted-store path, keyed per connection/endpoint.
    assert!(
        model
            .remember_provider_key(&first, "fixture-key-one")
            .is_ok()
    );
    assert!(
        model
            .remember_provider_key(&second, "fixture-key-two")
            .is_ok()
    );
    match model.test_provider_connection(&first) {
        Ok(count) => assert_eq!(count, 4, "fixture lists four models"),
        Err(error) => panic!("first connection test failed: {error}"),
    }
    match model.test_provider_connection(&second) {
        Ok(count) => assert_eq!(count, 4),
        Err(error) => panic!("second connection test failed: {error}"),
    }
    // Both independent servers saw their own credential, never the other connection's.
    let first_models_request = server_one
        .requests()
        .into_iter()
        .find(|request| request.method == "GET" && request.path == "/v1/models")
        .expect("server one models request");
    assert_eq!(
        first_models_request.authorization.as_deref(),
        Some("Bearer fixture-key-one")
    );
    let second_models_request = server_two
        .requests()
        .into_iter()
        .find(|request| request.method == "GET" && request.path == "/v1/models")
        .expect("server two models request");
    assert_eq!(
        second_models_request.authorization.as_deref(),
        Some("Bearer fixture-key-two")
    );

    // G: discovery through the production discovery path.
    assert_eq!(
        model.discover_models(&first_id),
        CommandOutcome::Ok,
        "{}",
        model.status
    );
    assert_eq!(
        model.discover_models(&second_id),
        CommandOutcome::Ok,
        "{}",
        model.status
    );
    let small_id = discovered_profile(&model, &first_id, MODEL_SMALL);
    let _alias_id = discovered_profile(&model, &first_id, MODEL_ALIAS);
    let slow_id = discovered_profile(&model, &first_id, MODEL_SLOW);
    let second_small = discovered_profile(&model, &second_id, MODEL_SMALL);
    assert_ne!(small_id, second_small);
    let observed = model
        .settings
        .agent
        .model_catalog
        .models
        .iter()
        .find(|profile| profile.id == small_id)
        .and_then(|profile| profile.observed.clone())
        .expect("provider listing recorded");
    assert_eq!(
        observed.context_tokens.map(|value| value.get()),
        Some(8192),
        "the explicit listing field is recorded as evidence"
    );

    // Add a quota and assign models so the existing ledger accounts usage exactly once.
    edit_catalogue_live(&mut model, |catalogue| {
        catalogue.quotas.push(TokenQuota {
            id: "pool".into(),
            tokens: 100_000,
            period: QuotaPeriod::Hour,
            window: QuotaWindow::Rolling,
        });
    })
    .expect("quota added");
    set_model_quotas_live(&mut model, &small_id, "pool").expect("quota assigned");
    set_model_quotas_live(&mut model, &slow_id, "pool").expect("quota assigned");

    // H: select the discovered model through the ordinary application selection path.
    assert_eq!(
        model.activate_and_select_model(&small_id),
        CommandOutcome::Ok,
        "{}",
        model.status
    );
    model.chat_session.context_free = true;

    // I/J/K: a real streamed chat through the production transport, usage and accounting.
    let reply = send_chat(&mut model, "Hello fixture");
    assert!(reply.contains("FIXTURE-OK"), "reply: {reply:?}");
    assert!(
        reply.contains("Příliš žluťoučký kůň"),
        "unicode reply: {reply:?}"
    );
    assert!(
        reply.contains('\n'),
        "multiline content preserved: {reply:?}"
    );
    let receipt = model
        .chat_session
        .last_receipt
        .clone()
        .expect("dispatch receipt recorded");
    assert_eq!(receipt.connection_id, first_id);
    assert_eq!(receipt.provider_model, MODEL_SMALL);
    assert_eq!(receipt.reported_tokens, Some(PROMPT_TOKENS + ANSWER_TOKENS));
    assert_eq!(receipt.charged, Some(PROMPT_TOKENS + ANSWER_TOKENS));
    assert!(!receipt.usage_missing);
    // An ordinary successful chat turn updates capability evidence with no extra network request.
    let evidence =
        rc_core::provider_evidence::ProviderEvidenceStore::load(&model.provider_evidence_path());
    for (operation, status) in [
        (
            rc_core::provider_operations::ProviderOperation::Generate,
            rc_core::provider_evidence::EvidenceStatus::Verified,
        ),
        (
            rc_core::provider_operations::ProviderOperation::Stream,
            rc_core::provider_evidence::EvidenceStatus::Verified,
        ),
        (
            rc_core::provider_operations::ProviderOperation::GetUsage,
            rc_core::provider_evidence::EvidenceStatus::Verified,
        ),
    ] {
        assert!(
            evidence.entries.iter().any(|entry| {
                entry.connection_id == first_id
                    && entry.model_id.as_deref() == Some(MODEL_SMALL)
                    && entry.operation == operation
                    && entry.status == status
                    && entry.source == rc_core::provider_evidence::EvidenceSource::OrdinaryOperation
            }),
            "ordinary chat must record {operation:?} evidence: {:?}",
            evidence.entries
        );
    }
    let chat_requests: Vec<RecordedRequest> = server_one
        .requests()
        .into_iter()
        .filter(|request| request.path == "/v1/chat/completions")
        .collect();
    assert_eq!(chat_requests.len(), 1, "one production HTTP request");
    let sent: Value = serde_json::from_str(chat_requests[0].body.as_deref().unwrap()).unwrap();
    assert_eq!(sent["stream"], true);
    assert_eq!(sent["model"], MODEL_SMALL);
    assert_eq!(
        chat_requests[0].authorization.as_deref(),
        Some("Bearer fixture-key-one")
    );

    // J cancellation: a slow streaming turn is interrupted through the production dispatcher
    // and HTTP transport; the reservation is settled honestly.
    let mut cancel_connection = first.clone();
    cancel_connection.id = "cancel-fixture".into();
    let slow_profile = rc_core::model_catalog::ModelProfile {
        id: "cancel-slow".into(),
        connection_id: cancel_connection.id.clone(),
        model_id: MODEL_SLOW.into(),
        enabled: true,
        capabilities: [Capability::Text].into_iter().collect(),
        quota_ids: vec!["pool".into()],
        ..rc_core::model_catalog::ModelProfile::default()
    };
    let cancel_catalogue = rc_core::model_catalog::ModelCatalog {
        connections: vec![cancel_connection.clone()],
        models: vec![slow_profile],
        quotas: vec![TokenQuota {
            id: "pool".into(),
            tokens: 100_000,
            period: QuotaPeriod::Hour,
            window: QuotaWindow::Rolling,
        }],
        routes: Vec::new(),
    };
    let mut cancel_ledger =
        rc_core::quota::QuotaLedger::new(&cancel_catalogue.quotas).expect("cancel ledger");
    cancel_ledger.set_path(profile.join("cancel-ledger.toml"));
    let mut cancel_credentials = rc_runtime::dispatch::ProviderCredentials::default();
    cancel_credentials.insert(
        cancel_connection
            .credential_slot()
            .expect("cancel credential slot"),
        "fixture-key-one".into(),
    );
    let cancel_backend = rc_runtime::dispatch::LlmBackend {
        credentials: cancel_credentials,
        ..rc_runtime::dispatch::LlmBackend::default()
    };
    let cancel_dispatcher = rc_runtime::dispatch::Dispatcher::new(cancel_backend);
    let control = StreamControl::default();
    let cancel_control = control.clone();
    let mut cancel_request = rc_runtime::dispatch::DispatchRequest::new(
        "cancel-1",
        "cancel-slow",
        vec![rc_llm::Message::user("Start a slow answer")],
        10,
        100,
    );
    cancel_request.allow_remote = true;
    let cancel_worker = std::thread::spawn(move || {
        let mut seen = 0usize;
        let outcome = cancel_dispatcher.dispatch_stream(
            &cancel_catalogue,
            &mut cancel_ledger,
            &cancel_request,
            &control,
            &mut |event| {
                if matches!(event, rc_llm::StreamEvent::Text(_)) {
                    seen += 1;
                }
            },
            1_795_780_800,
        );
        (outcome, seen)
    });
    assert!(
        wait_until(|| server_one.chat_requests_for(MODEL_SLOW) >= 1, 10),
        "the slow request never reached the fixture server"
    );
    std::thread::sleep(Duration::from_millis(150));
    cancel_control.cancel();
    let (cancel_outcome, streamed_events) = cancel_worker.join().expect("cancel worker");
    let cancel_receipt = cancel_outcome
        .receipt()
        .cloned()
        .unwrap_or_else(|| panic!("cancelled request has no receipt: {cancel_outcome:?}"));
    assert!(
        matches!(
            cancel_outcome,
            rc_runtime::dispatch::DispatchOutcome::Failed { .. }
        ),
        "cancelled request must not be answered: {cancel_outcome:?}"
    );
    assert!(
        cancel_receipt.usage_missing,
        "a cancelled stream without a usage chunk is marked as an estimate"
    );
    assert_eq!(
        cancel_receipt.charged,
        Some(cancel_receipt.reserved),
        "the reservation is charged in full for an interrupted generation"
    );
    assert!(
        streamed_events < 40,
        "cancellation interrupted the stream before the end ({streamed_events} text events)"
    );

    // L: save settings, restart the application model and restore the connection.
    let settings_path = profile.join("settings.toml");
    model.settings.save(&settings_path).expect("save settings");
    let reloaded_settings = Settings::load(&settings_path).expect("load settings");
    let saved_first = reloaded_settings
        .agent
        .model_catalog
        .connections
        .iter()
        .find(|connection| connection.id == first_id)
        .expect("first connection survives save/reload");
    assert_eq!(saved_first.kind, ProviderKind::OpenAiCompatible);
    assert_eq!(
        saved_first.definition_id.as_deref(),
        Some("fixture-generic")
    );
    assert_eq!(saved_first.base_url, server_one.base_url);
    assert_eq!(saved_first.requires_auth, Some(true));
    let saved_second = reloaded_settings
        .agent
        .model_catalog
        .connections
        .iter()
        .find(|connection| connection.id == second_id)
        .expect("second connection survives save/reload");
    assert_eq!(saved_second.base_url, server_two.base_url);
    assert_eq!(saved_second.display_name.as_deref(), Some("Fixture Two"));
    drop(model);
    let mut reopened = boot(profile, workspace.path(), reloaded_settings);
    reopened
        .unlock_secrets("fixture-passphrase")
        .expect("unlock the persisted credential store");
    let restarted_selection = reopened.activate_and_select_model(&small_id);
    assert!(
        matches!(
            restarted_selection,
            CommandOutcome::Ok | CommandOutcome::None
        ),
        "{:?} {}",
        restarted_selection,
        reopened.status
    );
    // The encrypted store supplied both credentials again; no re-entry is needed.
    assert!(reopened.test_provider_connection(&first).is_ok());
    reopened.chat_session.context_free = true;
    let reply_after_restart = send_chat(&mut reopened, "Hello again after restart");
    assert!(
        reply_after_restart.contains("FIXTURE-OK"),
        "restarted connection answers: {reply_after_restart:?}"
    );
    assert_eq!(server_one.chat_requests_for(MODEL_SMALL), 2);

    // N/M: remove the definition; the existing connection still works and is never replaced.
    std::fs::remove_file(profile.join("providers/fixture-generic.json"))
        .expect("remove definition");
    assert_eq!(
        reopened.definition_availability("fixture-generic"),
        rcommander::model::routing::DefinitionAvailability::Missing
    );
    let connection_before = reopened
        .settings
        .agent
        .model_catalog
        .connections
        .iter()
        .find(|connection| connection.id == first_id)
        .cloned()
        .expect("connection kept when definition disappears");
    let reply_without_definition = send_chat(&mut reopened, "Answer without the definition file");
    assert!(reply_without_definition.contains("FIXTURE-OK"));
    assert_eq!(
        reopened
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == first_id)
            .cloned()
            .unwrap(),
        connection_before,
        "an unavailable definition changes nothing about the connection"
    );
    assert_eq!(server_one.chat_requests_for(MODEL_SMALL), 3);

    // Reinstall the definition, disable it through the existing owner switch, verify graceful
    // handling, then re-enable it and recover the ability to create another instance.
    install_definition(
        profile,
        "fixture-generic.json",
        &definition_json(&server_one.base_url, true, None),
    );
    assert_eq!(
        reopened.definition_availability("fixture-generic"),
        rcommander::model::routing::DefinitionAvailability::Available
    );
    reopened
        .settings
        .plugins
        .disabled
        .push(provider_definition::definition_plugin_id("fixture-generic"));
    assert_eq!(
        reopened.definition_availability("fixture-generic"),
        rcommander::model::routing::DefinitionAvailability::Disabled
    );
    let reply_disabled = send_chat(&mut reopened, "Answer while the definition is disabled");
    assert!(reply_disabled.contains("FIXTURE-OK"));
    let usable_when_disabled: Vec<String> = reopened
        .provider_definitions()
        .usable()
        .filter(|loaded| {
            reopened
                .settings
                .plugins
                .is_enabled(&provider_definition::definition_plugin_id(
                    &loaded.definition.id,
                ))
        })
        .map(|loaded| loaded.definition.id.clone())
        .collect();
    assert!(!usable_when_disabled.contains(&"fixture-generic".to_string()));
    reopened.settings.plugins.disabled.clear();
    let restored = reopened
        .provider_definitions()
        .find("fixture-generic")
        .cloned()
        .expect("reinstalled definition discovered");
    let third = add_definition_live(&mut reopened, &restored.definition)
        .expect("reinstalled definition creates a fresh connection");
    assert_ne!(third.id, first_id);
    assert_ne!(third.id, second_id);
    assert_eq!(
        reopened.definition_availability("fixture-generic"),
        rcommander::model::routing::DefinitionAvailability::Available
    );

    // A reviewed generic turn with streaming switched off uses a canonical, unpadded
    // non-streaming body within the approved size and still delivers the answer.
    edit_catalogue_live(&mut reopened, |catalogue| {
        if let Some(connection) = catalogue
            .connections
            .iter_mut()
            .find(|connection| connection.id == first_id)
        {
            connection.supports_streaming = Some(false);
        }
    })
    .expect("non-streaming reviewed fixture configured");
    reopened.chat_session.context_free = true;
    let reviewed_reply = send_chat(&mut reopened, "Reviewed non-streaming fixture");
    assert!(reviewed_reply.contains("FIXTURE-OK"), "{reviewed_reply}");
    let reviewed_body = server_one
        .requests()
        .into_iter()
        .filter(|request| request.path == "/v1/chat/completions")
        .filter_map(|request| request.body)
        .next_back()
        .expect("reviewed non-streaming body recorded");
    assert_eq!(
        reviewed_body.trim_end(),
        reviewed_body,
        "reviewed body must not be whitespace-padded"
    );
    let sent: Value = serde_json::from_str(&reviewed_body).expect("valid JSON body");
    assert_eq!(sent["stream"], false);
    assert_eq!(sent["model"], MODEL_SMALL);
    assert!(sent.get("stream_options").is_none());
    assert!(sent.get("tools").is_none());
}

#[test]
fn missing_discovery_static_models_malformed_definitions_and_failures_are_handled() {
    let server = FixtureServer::start();
    server
        .state
        .models_available
        .store(false, Ordering::Relaxed);
    let profile_dir = tempfile::tempdir().expect("profile dir");
    let workspace = tempfile::tempdir().expect("workspace");
    let profile = profile_dir.path();
    let mut settings = Settings {
        language: "en".into(),
        ..Settings::default()
    };
    settings.agent.allow_remote_models = true;
    let mut model = boot(profile, workspace.path(), settings);

    // Malformed definition is reported without breaking the catalog.
    let providers_dir = profile.join("providers");
    std::fs::create_dir_all(&providers_dir).unwrap();
    std::fs::write(providers_dir.join("broken.json"), "{ not json").unwrap();
    let catalog = model.provider_definitions();
    assert!(
        catalog
            .problems
            .iter()
            .any(|problem| problem.file == "broken.json"),
        "malformed definition reported: {:?}",
        catalog.problems
    );
    assert!(
        catalog.find("broken").is_none() && catalog.definitions.iter().all(|loaded| loaded.bundled),
        "a malformed file does not hide the bundled presets or become a definition"
    );

    // Incompatible protocol definition parses but is refused for connection creation.
    std::fs::write(
        providers_dir.join("claude.json"),
        serde_json::to_string_pretty(&json!({
            "name": "anthropic-fixture",
            "engine": "anthropic",
            "base_url": "https://example.test/v1",
            "models": [{"name": "claude"}],
            "requires_auth": true
        }))
        .unwrap(),
    )
    .unwrap();
    let catalog = model.provider_definitions();
    let incompatible = catalog
        .find("anthropic-fixture")
        .expect("parsed incompatible definition");
    assert!(!provider_definition::integration(&incompatible.definition).is_usable());
    let error = add_definition_live(&mut model, &incompatible.definition).unwrap_err();
    assert!(
        error.contains("anthropic-fixture") || error.contains("protocol"),
        "{error}"
    );
    assert_eq!(
        model.definition_availability("anthropic-fixture"),
        rcommander::model::routing::DefinitionAvailability::Incompatible(
            "protocol_missing:anthropic".into()
        )
    );
    std::fs::remove_file(providers_dir.join("claude.json")).unwrap();

    // Static list definition: no /v1/models request is made and the known model works.
    install_definition(
        profile,
        "fixture-static.json",
        &definition_json(&server.base_url, false, Some("fixture-static-model")),
    );
    let catalog = model.provider_definitions();
    let static_definition = catalog
        .find("fixture-static")
        .expect("static definition")
        .clone();
    let static_connection = add_definition_live(&mut model, &static_definition.definition)
        .expect("static connection created");
    assert!(!static_connection.dynamic_model_discovery());
    assert_eq!(
        static_connection.manual_model_ids(),
        vec!["fixture-static-model".to_string()]
    );
    let before = server.request_count("GET", "/v1/models");
    let connection_id = static_connection.id.clone();
    // Test connection also lists static models without asking the server's /v1/models.
    let count = model
        .test_provider_connection(&static_connection)
        .expect("static list works");
    assert_eq!(count, 1);
    assert_eq!(
        server.request_count("GET", "/v1/models"),
        before,
        "static model list never calls /v1/models"
    );
    assert_eq!(
        model.discover_models(&connection_id),
        CommandOutcome::Ok,
        "{}",
        model.status
    );
    let static_profile = discovered_profile(&model, &connection_id, "fixture-static-model");
    assert_eq!(
        model.activate_and_select_model(&static_profile),
        CommandOutcome::Ok,
        "{}",
        model.status
    );
    // The static definition supplied a model identifier even though discovery is disabled.
    assert!(
        !server
            .requests()
            .iter()
            .any(|request| request.path == "/v1/models")
    );
    edit_catalogue_live(&mut model, |catalogue| {
        if let Some(profile) = catalogue.models.iter_mut().find(|m| m.id == static_profile) {
            profile.enabled = false;
        }
    })
    .expect("static fixture model stays off before the manual model is chosen");
    model.chat_session.context_free = true;
    // A discovered-but-unverified static model is not in the fixture's chat catalogue; use a
    // manual model identifier on a connection whose /v1/models endpoint is unavailable.
    let manual_connection =
        add_definition_live(&mut model, &static_definition.definition).expect("manual connection");
    let manual_id = add_manual_live(&mut model, &manual_connection.id, MODEL_SMALL, true)
        .expect("manual model added");
    assert_eq!(
        model.activate_and_select_model(&manual_id),
        CommandOutcome::Ok,
        "{}",
        model.status
    );
    let manual_provider = model
        .provider_for_connection(&manual_connection)
        .expect("provider built for manual model connection");
    let reply = manual_provider
        .chat(&ChatRequest::new(
            MODEL_SMALL,
            vec![Message::user("Discovery unsupported but manual model used")],
        ))
        .expect("manual model works although discovery failed");
    assert_eq!(reply.content, EXPECTED_REPLY);
}

#[test]
fn malformed_responses_unsupported_capabilities_auth_redirects_and_dead_servers_are_clear() {
    let server = FixtureServer::start();
    server.require_auth("secret-value-must-not-leak");
    let profile_dir = tempfile::tempdir().expect("profile dir");
    let workspace = tempfile::tempdir().expect("workspace");
    let profile = profile_dir.path();
    let mut settings = Settings {
        language: "en".into(),
        ..Settings::default()
    };
    settings.agent.allow_remote_models = true;
    let mut model = boot(profile, workspace.path(), settings);

    install_definition(
        profile,
        "fixture-generic.json",
        &definition_json(&server.base_url, true, None),
    );
    let definition = model
        .provider_definitions()
        .find("fixture-generic")
        .cloned()
        .unwrap()
        .definition;
    let connection = add_definition_live(&mut model, &definition).expect("connection");

    // Missing credentials: clear error that does not echo a stored secret.
    let denied = model
        .test_provider_connection(&connection)
        .expect_err("server rejects missing credentials");
    assert!(denied.contains("rejected the credentials"), "{denied}");
    assert!(!denied.contains("secret-value-must-not-leak"));

    // Correct credential makes the connection work; errors never contain the key.
    model
        .remember_provider_key(&connection, "secret-value-must-not-leak")
        .expect("store key");
    assert!(model.test_provider_connection(&connection).is_ok());
    let working_provider = model
        .provider_for_connection(&connection)
        .expect("provider built");
    let request = ChatRequest::new(MODEL_SMALL, vec![Message::user("hi")]);
    let plain = working_provider.chat(&request).expect("non-streaming chat");
    assert_eq!(plain.content, EXPECTED_REPLY);
    assert_eq!(plain.prompt_tokens, Some(PROMPT_TOKENS));
    assert_eq!(plain.answer_tokens, Some(ANSWER_TOKENS));

    // Streaming-disabled connection uses a non-streaming request and still delivers text.
    let mut no_stream = connection.clone();
    no_stream.supports_streaming = Some(false);
    let no_stream_provider = model
        .provider_for_connection(&no_stream)
        .expect("provider built");
    let mut events = 0usize;
    let mut text = String::new();
    let reply = no_stream_provider
        .chat_stream_controlled(
            &ChatRequest::new(MODEL_ALIAS, vec![Message::user("hi")]),
            &StreamControl::default(),
            &mut |event| {
                events += 1;
                if let rc_llm::StreamEvent::Text(piece) = event {
                    text.push_str(piece);
                }
            },
        )
        .expect("non-streaming fallback");
    assert_eq!(reply.content, "FIXTURE-ALIAS-OK");
    assert_eq!(text, "FIXTURE-ALIAS-OK");
    assert!(events >= 1);

    // Unsupported capabilities are refused rather than sent speculatively.
    let tool_request =
        ChatRequest::new(MODEL_SMALL, vec![Message::user("hi")]).tools(vec![ToolSpec::new(
            "read",
            "read a file",
            json!({"type": "object"}),
        )]);
    let tool_error = working_provider
        .chat(&tool_request)
        .expect_err("tools are not assumed");
    assert!(
        tool_error
            .to_string()
            .contains("tool calling has not been verified"),
        "{tool_error}"
    );
    let mut reasoning_request = ChatRequest::new(MODEL_SMALL, vec![Message::user("hi")]);
    reasoning_request.reasoning = Some(ReasoningControl::Off);
    let reasoning_error = working_provider
        .chat(&reasoning_request)
        .expect_err("reasoning controls are not assumed");
    assert!(
        reasoning_error
            .to_string()
            .contains("reasoning controls have not been verified"),
        "{reasoning_error}"
    );

    // Malformed non-stream and stream responses are clear errors.
    let malformed_plain = working_provider
        .chat(&ChatRequest::new(
            MODEL_MALFORMED,
            vec![Message::user("hi")],
        ))
        .expect_err("malformed JSON refused");
    assert!(
        malformed_plain
            .to_string()
            .contains("incompatible OpenAI-compatible response"),
        "{malformed_plain}"
    );
    let malformed_stream = working_provider
        .chat_stream_controlled(
            &ChatRequest::new(MODEL_MALFORMED, vec![Message::user("hi")]),
            &StreamControl::default(),
            &mut |_| {},
        )
        .expect_err("malformed stream refused");
    assert!(
        malformed_stream
            .to_string()
            .contains("incompatible OpenAI-compatible response")
            || malformed_stream
                .to_string()
                .contains("invalid Chat Completions JSON"),
        "{malformed_stream}"
    );

    // Model absent on the server -> clear 404 style message.
    let absent = working_provider
        .chat(&ChatRequest::new(
            "no-such-model",
            vec![Message::user("hi")],
        ))
        .expect_err("missing model refused");
    assert!(absent.to_string().contains("not found"), "{absent}");

    // Server error status is reported without leaking the credential.
    let failed = working_provider
        .chat(&ChatRequest::new(
            "fixture-error",
            vec![Message::user("hi")],
        ))
        .expect_err("server failure reported");
    assert!(failed.to_string().contains("503"), "{failed}");
    assert!(!failed.to_string().contains("secret-value-must-not-leak"));

    // Provider returns an alias instead of the requested id: accepted, accounting identity kept.
    let alias = working_provider
        .chat(&ChatRequest::new(MODEL_ALIAS, vec![Message::user("hi")]))
        .expect("alias response accepted");
    assert_eq!(alias.model, MODEL_ALIAS);
    assert_eq!(alias.content, "FIXTURE-ALIAS-OK");

    // Missing usage is accepted as None rather than invented.
    let no_usage = working_provider
        .chat(&ChatRequest::new(MODEL_NO_USAGE, vec![Message::user("hi")]))
        .expect("usage-less response accepted");
    assert_eq!(no_usage.prompt_tokens, None);
    assert_eq!(no_usage.answer_tokens, None);

    // Redirects are refused and never followed with the credential.
    let mut redirect = connection.clone();
    redirect.id = "redirect-fixture".into();
    redirect.base_url = format!("http://127.0.0.1:{}/redirect/v1", server.port);
    let mut redirect_connection = redirect.clone();
    redirect_connection.requires_auth = Some(false);
    // Store a key for the redirect slot too to prove it is sent once and never followed.
    model
        .remember_provider_key(&redirect, "secret-value-must-not-leak")
        .expect("redirect slot key");
    let redirect_provider = model
        .provider_for_connection(&redirect)
        .expect("redirect provider built");
    let before = server.requests().len();
    let redirect_error = redirect_provider
        .list_models()
        .expect_err("redirect refused");
    assert!(
        redirect_error.to_string().contains("redirected"),
        "{redirect_error}"
    );
    assert_eq!(
        server.requests().len(),
        before + 1,
        "a redirect is not followed"
    );
    assert!(
        !redirect_error
            .to_string()
            .contains("secret-value-must-not-leak")
    );

    // Dead server: actionable not-running message.
    let dead_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_port = dead_listener.local_addr().unwrap().port();
    drop(dead_listener);
    let mut dead = connection.clone();
    dead.id = "dead-fixture".into();
    dead.base_url = format!("http://127.0.0.1:{dead_port}/v1");
    let dead_error = model
        .test_provider_connection(&dead)
        .expect_err("dead server reported");
    assert!(
        dead_error.contains("not running") || dead_error.contains("unreachable"),
        "{dead_error}"
    );

    // Stream with stream_options rejected is retried once without it.
    let mut fallback = connection.clone();
    fallback.id = "fallback-fixture".into();
    server
        .state
        .reject_stream_options
        .store(true, Ordering::Relaxed);
    model
        .remember_provider_key(&fallback, "secret-value-must-not-leak")
        .expect("fallback key");
    let fallback_provider = model
        .provider_for_connection(&fallback)
        .expect("fallback provider");
    let reply = fallback_provider
        .chat_stream_controlled(
            &ChatRequest::new(MODEL_SMALL, vec![Message::user("hi")]),
            &StreamControl::default(),
            &mut |_| {},
        )
        .expect("stream_options fallback succeeds");
    assert_eq!(reply.content, EXPECTED_REPLY);
    // Usage was still provided by the fixture on the retry.
    assert_eq!(reply.prompt_tokens, Some(PROMPT_TOKENS));
    let bodies: Vec<Value> = server
        .requests()
        .into_iter()
        .filter(|request| request.path == "/v1/chat/completions")
        .filter_map(|request| request.body)
        .filter_map(|body| serde_json::from_str::<Value>(&body).ok())
        .filter(|body| body["model"] == MODEL_SMALL)
        .collect();
    assert!(
        bodies
            .iter()
            .any(|body| body.get("stream_options").is_none())
            && bodies
                .iter()
                .any(|body| body.get("stream_options").is_some()),
        "first attempt had stream_options, retry did not"
    );
    server
        .state
        .reject_stream_options
        .store(false, Ordering::Relaxed);
}

#[test]
fn fixture_server_handles_split_http_request_without_connection_reset() {
    let server = FixtureServer::start();
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).expect("connect fixture");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .write_all(b"GET /v1/models HTTP/1.1\r\nHost: 127.0.0.1\r\n")
        .unwrap();
    stream.flush().unwrap();
    std::thread::sleep(Duration::from_millis(20));
    stream.write_all(b"\r\n").unwrap();
    stream.flush().unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.contains("200 OK"), "{response}");
    assert!(response.contains("fixture-small"), "{response}");
}
