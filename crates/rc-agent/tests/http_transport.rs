//! Integration tests for the MCP HTTP transport over the shared `rc-network` stack.
//!
//! These use real sockets and real HTTP framing, so they cover what a scripted
//! in-memory peer cannot: session headers, event streams, authentication status
//! codes, redirects, bounded bodies and cancellation.
//!
//! Every fixture is local, bounded and disposable; nothing here reaches a real
//! external service.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rc_agent::{McpClient, McpClientConfig, McpError};
use serde_json::{Value, json};

/// One request the fixture received.
#[derive(Clone, Debug, Default)]
struct Received {
    head: String,
    body: String,
}

impl Received {
    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

/// A local server that answers the `n`th connection with the `n`th script entry.
struct Fixture {
    url: String,
    received: Arc<Mutex<Vec<Received>>>,
    connections: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Fixture {
    fn start(script: Vec<String>) -> Fixture {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("address");
        listener.set_nonblocking(true).expect("nonblocking");
        let url = format!("http://{address}/mcp");
        let received = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(AtomicUsize::new(0));
        let log = Arc::clone(&received);
        let counter = Arc::clone(&connections);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            // Keep the remaining script available until the test finishes, even
            // when a busy CI runner delays the next MCP exchange. Drop signals
            // shutdown; the deadline and socket timeouts bound a broken test.
            let mut served = 0;
            while served < script.len()
                && !stopped.load(Ordering::Acquire)
                && std::time::Instant::now() < deadline
            {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        counter.fetch_add(1, Ordering::SeqCst);
                        stream.set_nonblocking(false).expect("blocking connection");
                        stream
                            .set_write_timeout(Some(Duration::from_secs(5)))
                            .expect("write timeout");
                        if let Some(request) = read_request(&stream) {
                            log.lock().unwrap().push(request);
                            let _ = stream.write_all(script[served].as_bytes());
                            let _ = stream.shutdown(Shutdown::Write);
                            served += 1;
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("fixture accept failed: {error}"),
                }
            }
        });
        Fixture {
            url,
            received,
            connections,
            stop,
            handle: Some(handle),
        }
    }

    fn requests(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Read one HTTP request from `stream`.
fn read_request(stream: &TcpStream) -> Option<Received> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut head = String::new();
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap_or(0);
        }
        head.push_str(&line);
        if line == "\r\n" || line == "\n" {
            break;
        }
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).ok()?;
    Some(Received {
        head,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn json_response(payload: &Value) -> String {
    let body = payload.to_string();
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn event_stream_response(events: &[String]) -> String {
    let mut body = String::new();
    for event in events {
        body.push_str("event: message\n");
        body.push_str(&format!("data: {event}\n\n"));
    }
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn initialize_result(request: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": request["id"],
        "result": {
            "protocolVersion": "2025-06-18",
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "fixture", "version": "1.0.0" },
        },
    })
}

fn tool_list_result(request: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": request["id"],
        "result": { "tools": [{
            "name": "echo",
            "title": "Echo",
            "description": "Echo a value.",
            "inputSchema": { "type": "object", "properties": { "v": { "type": "string" } } },
        }] },
    })
}

fn tool_call_result(request: &Value, text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": request["id"],
        "result": { "content": [{ "type": "text", "text": text }], "isError": false },
    })
}

/// The three answers a normal handshake consumes.
fn handshake_script() -> Vec<String> {
    let initialize = initialize_result(&json!({ "id": 1 }));
    let acknowledged =
        "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string();
    let tools = tool_list_result(&json!({ "id": 2 }));
    vec![
        json_response(&initialize),
        acknowledged,
        json_response(&tools),
    ]
}

// -------------------------------------------------------------------- helpers

/// A test-owned broker that approves exactly one loopback endpoint.
///
/// The HTTP transport never authorizes itself, so every fixture names the endpoint
/// it approved. This mirrors production, where the application passes its own
/// broker and the grant is visible on the security page.
fn loopback_broker(url: &str) -> std::sync::Arc<rc_network::egress::EgressBroker> {
    use rc_network::egress::{EgressGrant, OriginScope, WebOperation, Zone};
    let broker = rc_network::egress::EgressBroker::new(
        std::sync::Arc::new(rc_core::policy::Policy::for_user_profile(None)),
        std::sync::Arc::new(rc_network::dns::SystemResolver),
    );
    broker
        .grant(
            EgressGrant::new("fixture", "the test endpoint", &[WebOperation::Mcp])
                .origin(OriginScope::from_url(url).expect("an exact origin"))
                .zones(&[Zone::Loopback])
                .requests(64),
        )
        .expect("the grant is valid");
    std::sync::Arc::new(broker)
}

/// Connect to a fixture through an explicit loopback broker.
fn connect(config: &McpClientConfig) -> Result<McpClient, McpError> {
    let rc_agent::Transport::Http { url, .. } = &config.transport else {
        panic!("not an HTTP configuration");
    };
    McpClient::connect_with_egress(config, Default::default(), loopback_broker(url), "test:mcp")
}

// -------------------------------------------------------------------- tests

#[test]
fn the_fixture_waits_for_a_delayed_next_handshake_request() {
    let fixture = Fixture::start(handshake_script());
    let address = fixture
        .url
        .trim_start_matches("http://")
        .trim_end_matches("/mcp");
    let requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    ];
    for (index, request) in requests.iter().enumerate() {
        if index == 1 {
            // The old fixture discarded its remaining script after 500 ms idle.
            std::thread::sleep(Duration::from_millis(750));
        }
        let mut stream = TcpStream::connect(address).expect("fixture still listening");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let body = request.to_string();
        write!(
            stream,
            "POST /mcp HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(
            response.starts_with(if index == 1 {
                "HTTP/1.1 202"
            } else {
                "HTTP/1.1 200"
            }),
            "{response}"
        );
    }
    assert_eq!(fixture.connections(), 3);
    assert_eq!(
        fixture.requests()[1].json()["method"],
        "notifications/initialized"
    );
}


#[test]
fn an_event_stream_answer_is_parsed_and_stopped_at_our_message() {
    let noise = json!({
        "jsonrpc": "2.0",
        "method": "notifications/progress",
        "params": { "progress": 50 },
    })
    .to_string();
    let wrong_id = tool_list_result(&json!({ "id": 9 })).to_string();
    let answer = tool_list_result(&json!({ "id": 2 })).to_string();
    let mut script = handshake_script();
    // `tools/list` (id 2) is answered over an event stream that first carries a
    // notification and an answer to a different request.
    script[2] = event_stream_response(&[noise, wrong_id, answer]);
    let fixture = Fixture::start(script);

    let config = McpClientConfig::http("stream", fixture.url.clone()).with_timeout_ms(5_000);
    let client = connect(&config).expect("the event stream answers");
    assert_eq!(client.tools().len(), 1);
    assert_eq!(client.tools()[0].name, "echo");
}

#[test]
fn a_session_id_is_echoed_and_the_protocol_version_is_reported() {
    let payload = initialize_result(&json!({ "id": 1 })).to_string();
    let acknowledged = "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    let tools = tool_list_result(&json!({ "id": 2 })).to_string();
    let fixture = Fixture::start(vec![
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: session-7\r\nMCP-Protocol-Version: 2025-06-18\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        ),
        acknowledged.to_string(),
        json_response(&serde_json::from_str(&tools).unwrap()),
    ]);
    let config = McpClientConfig::http("session", fixture.url.clone()).with_timeout_ms(5_000);
    let client = connect(&config).expect("handshake");
    assert_eq!(client.session_id(), Some("session-7"));
    assert_eq!(client.protocol_version(), Some("2025-06-18"));

    let requests = fixture.requests();
    assert_eq!(fixture.connections(), 3);
    assert_eq!(requests.len(), 3);
    // The handshake request itself must not claim a session it does not have.
    assert!(requests[0].header("mcp-session-id").is_none());
    // Every request after it carries the session and the negotiated revision.
    for request in &requests[1..] {
        assert_eq!(request.header("mcp-session-id"), Some("session-7"));
        assert_eq!(request.header("mcp-protocol-version"), Some("2025-06-18"));
    }
}

#[test]
fn endpoint_authentication_and_proxy_authentication_stay_distinct() {
    let unauthorized =
        "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string();
    let fixture = Fixture::start(vec![unauthorized]);
    let config = McpClientConfig::http("locked", fixture.url.clone()).with_timeout_ms(3_000);
    let error = connect(&config).expect_err("401 is refused");
    assert!(
        matches!(error, McpError::Authentication { status: 401 }),
        "{error:?}"
    );

    let challenge = "HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: NTLM\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string();
    let fixture = Fixture::start(vec![challenge]);
    let config = McpClientConfig::http("proxied", fixture.url.clone()).with_timeout_ms(3_000);
    let error = connect(&config).expect_err("407 is refused");
    match error {
        McpError::ProxyAuthentication { mechanisms } => {
            assert_eq!(mechanisms, vec!["ntlm".to_string()]);
        }
        other => panic!("expected a proxy challenge, got {other:?}"),
    }
}

#[test]
fn a_redirect_is_refused_and_the_token_is_not_forwarded() {
    let redirect = "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:9/other\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string();
    let fixture = Fixture::start(vec![redirect]);
    let mut config =
        McpClientConfig::http("redirected", fixture.url.clone()).with_timeout_ms(3_000);
    if let rc_agent::Transport::Http { ref mut token, .. } = config.transport {
        *token = Some("secret-token".to_string());
    }
    let error = connect(&config).expect_err("a redirect is not followed");
    assert!(error.to_string().contains("redirect"), "{error}");
    // Exactly one connection: the redirect target was never contacted.
    assert_eq!(fixture.connections(), 1);
    // The token went to the configured endpoint (which is what the user approved).
    assert_eq!(
        fixture.requests()[0].header("authorization"),
        Some("Bearer secret-token")
    );
}

#[test]
fn malformed_events_are_skipped_instead_of_accepted() {
    // The stream carries junk, invalid JSON and a response for another id; none of
    // them is the answer, so the client must not invent one.
    let mut script = handshake_script();
    script[2] = event_stream_response(&[
        "not json at all".to_string(),
        "{\"jsonrpc\":\"2.0\",\"id\":99,\"result\":{}}".to_string(),
        "[]".to_string(),
    ]);
    let fixture = Fixture::start(script);
    let config = McpClientConfig::http("junk", fixture.url.clone()).with_timeout_ms(3_000);
    let client = connect(&config).expect("the handshake itself succeeds");
    // Discovery failed, and the failure is reported instead of an empty tool list.
    assert!(client.published_tools().is_err());
}

#[test]
fn an_oversized_response_is_refused() {
    let body = "x".repeat(9 * 1024 * 1024);
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let fixture = Fixture::start(vec![response]);
    let config = McpClientConfig::http("huge", fixture.url.clone()).with_timeout_ms(5_000);
    let error = connect(&config).expect_err("bounded");
    assert!(
        matches!(error, McpError::Transport(_) | McpError::Protocol(_)),
        "{error:?}"
    );
}

#[test]
fn a_silent_endpoint_produces_a_typed_timeout() {
    // A server that accepts and never answers.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    std::thread::spawn(move || {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept() {
            held.push(stream);
        }
    });
    let config =
        McpClientConfig::http("silent", format!("http://{address}/mcp")).with_timeout_ms(250);
    let error = connect(&config).expect_err("no answer");
    assert!(matches!(error, McpError::Timeout(250)), "{error:?}");
}

#[test]
fn a_cancelled_control_stops_the_next_exchange() {
    let mut script = handshake_script();
    script.push(json_response(&tool_call_result(
        &json!({ "id": 3 }),
        "ignored",
    )));
    let fixture = Fixture::start(script);
    let config = McpClientConfig::http("cancel", fixture.url.clone()).with_timeout_ms(3_000);
    let mut client = connect(&config).expect("handshake");
    let control = client.control();
    control.cancel();
    let error = client
        .call_tool("echo", json!({ "v": "x" }))
        .expect_err("cancelled");
    assert!(matches!(error, McpError::Cancelled), "{error:?}");
}

#[test]
fn a_json_answer_round_trips_and_preserves_tool_results() {
    let mut script = handshake_script();
    script.push(json_response(&tool_call_result(
        &json!({ "id": 3 }),
        "pong",
    )));
    let fixture = Fixture::start(script);
    let config = McpClientConfig::http("plain", fixture.url.clone()).with_timeout_ms(3_000);
    let mut client = connect(&config).expect("handshake");
    let result = client
        .call_tool("echo", json!({ "v": "ping" }))
        .expect("call");
    assert_eq!(result.text, "pong");
    assert!(!result.is_error);
    let requests = fixture.requests();
    let call = requests.last().expect("a tool call was sent");
    assert_eq!(call.json()["method"], "tools/call");
    assert_eq!(call.json()["params"]["name"], "echo");
}

#[test]
fn a_refused_endpoint_is_not_retried() {
    let unauthorized =
        "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string();
    let fixture = Fixture::start(vec![unauthorized.clone(), unauthorized]);
    let config = McpClientConfig::http("retry", fixture.url.clone()).with_timeout_ms(3_000);
    assert!(connect(&config).is_err());
    std::thread::sleep(Duration::from_millis(150));
    // One request only: rejected credentials are never replayed automatically.
    assert_eq!(fixture.connections(), 1);
}

#[test]
fn http_failure_does_not_quote_the_remote_body() {
    let body = "sensitive-fixture-text";
    let server = Fixture::start(vec![format!(
        "HTTP/1.1 500 Error\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )]);
    let config = McpClientConfig::http("failure", server.url.clone()).with_timeout_ms(3_000);
    let error = connect(&config).unwrap_err().to_string();
    assert!(error.contains("500"));
    assert!(!error.contains(body));
    assert_eq!(server.connections(), 1);
}

#[test]
fn an_established_http_session_rejects_identity_changes() {
    for changed in [
        "Mcp-Session-Id: changed",
        "MCP-Protocol-Version: 2020-01-01",
    ] {
        let mut script = handshake_script();
        script[0] = script[0].replacen(
            "\r\n",
            "\r\nMcp-Session-Id: initial\r\nMCP-Protocol-Version: 2025-06-18\r\n",
            1,
        );
        let reply = json_response(&tool_call_result(&json!({"id": 3}), "untrusted result"));
        script.push(reply.replacen("\r\n", &format!("\r\n{changed}\r\n"), 1));
        let server = Fixture::start(script);
        let config = McpClientConfig::http("identity", server.url.clone()).with_timeout_ms(3_000);
        let mut client = connect(&config).unwrap();
        assert!(matches!(
            client.call_tool("echo", json!({})),
            Err(McpError::Protocol(_))
        ));
        assert_eq!(client.session_id(), Some("initial"));
        assert_eq!(server.connections(), 4);
    }
}
