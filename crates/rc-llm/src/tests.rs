//! Provider tests against an in-process HTTP server: no network, no Ollama needed.

use super::*;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

/// A one-shot HTTP server that answers each request with a canned response.
pub struct FakeServer {
    pub base_url: String,
    pub requests: Arc<Mutex<Vec<String>>>,
    pub request_headers: Arc<Mutex<Vec<String>>>,
}

impl FakeServer {
    /// Serve `routes`: `(path, status, body)`; unknown paths answer 404.
    pub fn start(routes: Vec<(String, u16, String)>) -> FakeServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        let request_headers = Arc::new(Mutex::new(Vec::new()));
        let header_log = request_headers.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                    continue;
                }
                let mut content_length = 0usize;
                let mut headers = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    headers.push_str(&line);
                    let lower = line.to_ascii_lowercase();
                    if let Some(value) = lower.strip_prefix("content-length:") {
                        content_length = value.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; content_length];
                if content_length > 0 {
                    use std::io::Read;
                    let _ = reader.read_exact(&mut body);
                }
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                log.lock()
                    .unwrap()
                    .push(format!("{path} {}", String::from_utf8_lossy(&body)));
                header_log.lock().unwrap().push(headers);
                let (status, response) = routes
                    .iter()
                    .find(|(route, _, _)| *route == path)
                    .map(|(_, status, body)| (*status, body.clone()))
                    .unwrap_or((404, "{\"error\":\"not found\"}".to_string()));
                let reply = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response.len(),
                    response
                );
                let _ = stream.write_all(reply.as_bytes());
                let _ = stream.flush();
            }
        });
        FakeServer {
            base_url: format!("http://{address}"),
            requests,
            request_headers,
        }
    }
}

const TAGS: &str = r#"{"models":[
 {"name":"qwen2.5-coder:7b","size":4700000000,"details":{"parameter_size":"7.6B"},"capabilities":["completion","tools"]},
 {"name":"llama3.2:3b","size":2000000000,"details":{"parameter_size":"3.2B"},"capabilities":["completion"]},
 {"name":"","size":0}
]}"#;

const CHAT: &str = r#"{"model":"qwen2.5-coder:7b","message":{"role":"assistant","content":"Hello from the model"},"done_reason":"stop","prompt_eval_count":12,"eval_count":5}"#;

#[test]
fn models_are_listed_with_their_capabilities() {
    let server = FakeServer::start(vec![("/api/tags".to_string(), 200, TAGS.to_string())]);
    let provider = OllamaProvider::new(&server.base_url);
    let models = provider.list_models().unwrap();
    assert_eq!(models.len(), 2, "the nameless entry is dropped");
    assert_eq!(models[0].id, "qwen2.5-coder:7b");
    assert!(models[0].supports_tools());
    assert_eq!(models[0].parameters.as_deref(), Some("7.6B"));
    assert!(!models[1].supports_tools());
    assert!(models[0].describe().contains("7.6B"));
    assert_eq!(provider.kind(), "ollama");
    assert!(provider.is_available());
}

#[test]
fn ollama_details_distinguish_local_weights_from_cloud_and_unknown() {
    for (body, local) in [
        (
            r#"{"capabilities":["completion"],"details":{"format":"gguf"}}"#,
            true,
        ),
        (
            r#"{"capabilities":["completion"],"details":{"format":"gguf"},"remote_host":"https://ollama.com"}"#,
            false,
        ),
        (
            r#"{"capabilities":["completion"],"remote_model":"upstream"}"#,
            false,
        ),
        (r#"{"capabilities":["completion"]}"#, false),
    ] {
        let server = FakeServer::start(vec![("/api/show".into(), 200, body.into())]);
        let provider = OllamaProvider::new(&server.base_url);
        let details = provider.model_details("selected:1b").unwrap().unwrap();
        assert_eq!(details.capabilities, ["completion"]);
        assert_eq!(details.local_weights, local);
        assert_eq!(
            server.requests.lock().unwrap().as_slice(),
            [r#"/api/show {"model":"selected:1b"}"#]
        );
    }
}

#[test]
fn a_question_is_answered_and_the_request_shape_is_right() {
    let server = FakeServer::start(vec![("/api/chat".to_string(), 200, CHAT.to_string())]);
    let provider = OllamaProvider::new(&server.base_url);
    let request = ChatRequest::new(
        "qwen2.5-coder:7b",
        vec![
            Message::system("You are terse."),
            Message::user("Say hello"),
        ],
    )
    .temperature(0.2);
    let reply = provider.chat(&request).unwrap();
    assert_eq!(reply.content, "Hello from the model");
    assert_eq!(reply.done_reason.as_deref(), Some("stop"));
    assert_eq!(reply.answer_tokens, Some(5));

    let sent = server.requests.lock().unwrap().clone();
    let body = &sent[0];
    assert!(body.starts_with("/api/chat "), "{body}");
    assert!(body.contains("\"model\":\"qwen2.5-coder:7b\""), "{body}");
    assert!(body.contains("\"role\":\"system\""), "{body}");
    assert!(body.contains("\"stream\":false"), "{body}");
    assert!(body.contains("\"temperature\":0.2"), "{body}");
}

#[test]
fn a_server_that_is_not_there_explains_itself() {
    // An unavailable loopback port may refuse immediately or consume the
    // connection deadline, depending on the operating system.
    let provider = OllamaProvider::new("http://127.0.0.1:1").with_timeout(Duration::from_secs(2));
    let error = provider.list_models().unwrap_err();
    match error.transport {
        Some(rc_network::http::HttpErrorKind::Connection) => {
            assert!(error.to_string().contains("cannot reach"), "{error}");
        }
        Some(rc_network::http::HttpErrorKind::TimedOut) => {
            assert!(error.to_string().contains("deadline expired"), "{error}");
        }
        _ => panic!("unexpected transport error: {error}"),
    }
    assert!(!provider.is_available());
}

#[test]
fn an_http_error_and_a_provider_error_are_reported() {
    let server = FakeServer::start(vec![("/api/tags".to_string(), 500, "{}".to_string())]);
    let provider = OllamaProvider::new(&server.base_url);
    assert!(
        provider
            .list_models()
            .unwrap_err()
            .to_string()
            .contains("500")
    );

    let failing = FakeServer::start(vec![(
        "/api/chat".to_string(),
        200,
        r#"{"error":"model 'nope' not found"}"#.to_string(),
    )]);
    let provider = OllamaProvider::new(&failing.base_url);
    let error = provider
        .chat(&ChatRequest::new("nope", vec![Message::user("hi")]))
        .unwrap_err();
    assert!(error.to_string().contains("not found"), "{error}");
}

#[test]
fn malformed_json_is_an_error_not_a_panic() {
    let server = FakeServer::start(vec![("/api/tags".to_string(), 200, "not json".to_string())]);
    let provider = OllamaProvider::new(&server.base_url);
    assert!(provider.list_models().is_err());

    assert!(parse_models("").is_err());
    assert!(
        parse_chat("{\"model\": ").is_err(),
        "truncated JSON is refused"
    );
    assert!(parse_chat("").is_err());
    // A well-formed answer without a message body is empty, not a failure.
    let reply = parse_chat(r#"{"model":"m"}"#).unwrap();
    assert_eq!(reply.content, "");
}

#[test]
fn a_sizes_and_roles_are_rendered_for_the_picker() {
    assert!(format_size(1024).contains("1.0 KB"));
    assert!(format_size(5_000_000_000).contains("GB"));
    assert_eq!(Role::System.as_str(), "system");
    assert_eq!(Role::User.as_str(), "user");
    assert_eq!(Role::Assistant.as_str(), "assistant");
    let model = Model {
        id: "m".into(),
        size: None,
        digest: None,
        parameters: None,
        capabilities: Vec::new(),
        context_tokens: None,
    };
    assert_eq!(model.describe(), "m");
}

#[test]
fn the_local_ollama_is_probed_when_one_is_running() {
    // Not a unit test: it only asserts something when a real Ollama answers. It never fails
    // when there is none, so the suite stays offline.
    let provider = OllamaProvider::default().with_timeout(Duration::from_millis(800));
    if let Ok(models) = provider.list_models() {
        println!("local Ollama offers {} model(s)", models.len());
        for model in models.iter().take(8) {
            println!("  {}", model.describe());
        }
    }
}

/// A server that streams a chunked NDJSON answer, like Ollama does.
fn streaming_server(chunks: Vec<String>) -> FakeServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                continue;
            }
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_length = value.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; content_length];
            if content_length > 0 {
                use std::io::Read;
                let _ = reader.read_exact(&mut body);
            }
            log.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&body).to_string());
            let head = "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(head.as_bytes());
            for chunk in &chunks {
                let payload = format!("{chunk}\n");
                let _ = stream.write_all(format!("{:x}\r\n", payload.len()).as_bytes());
                let _ = stream.write_all(payload.as_bytes());
                let _ = stream.write_all(b"\r\n");
                let _ = stream.flush();
            }
            let _ = stream.write_all(b"0\r\n\r\n");
            let _ = stream.flush();
        }
    });
    FakeServer {
        base_url: format!("http://{address}"),
        requests,
        request_headers: Default::default(),
    }
}

#[test]
fn a_streamed_answer_arrives_in_pieces() {
    let server = streaming_server(vec![
        r#"{"model":"m","message":{"content":"Hel"},"done":false}"#.to_string(),
        r#"{"model":"m","message":{"content":"lo "},"done":false}"#.to_string(),
        r#"{"model":"m","message":{"content":"there"},"done":false}"#.to_string(),
        r#"{"model":"m","message":{"content":""},"done":true,"done_reason":"stop","eval_count":7}"#
            .to_string(),
    ]);
    let provider = OllamaProvider::new(&server.base_url);
    let mut pieces: Vec<String> = Vec::new();
    let reply = provider
        .chat_stream(
            &ChatRequest::new("m", vec![Message::user("hi")]),
            &mut |chunk| pieces.push(chunk.to_string()),
        )
        .unwrap();
    assert_eq!(reply.content, "Hello there");
    assert_eq!(reply.done_reason.as_deref(), Some("stop"));
    assert_eq!(reply.answer_tokens, Some(7));
    assert_eq!(pieces, vec!["Hel", "lo ", "there"], "three visible pieces");
    // The request asked for a stream.
    let sent = server.requests.lock().unwrap().clone();
    assert!(sent[0].contains("\"stream\":true"), "{}", sent[0]);
}

#[test]
fn an_ollama_stream_without_a_terminal_done_marker_is_incomplete() {
    for line in [
        r#"{"message":{"content":"partial"},"done":false}"#,
        r#"{"message":{"content":"partial"},"done":false,"done_reason":"stop"}"#,
    ] {
        let server = streaming_server(vec![line.to_string()]);
        let provider = OllamaProvider::new(&server.base_url);
        let mut visible = String::new();
        let error = provider
            .chat_stream(
                &ChatRequest::new("m", vec![Message::user("hi")]),
                &mut |chunk| visible.push_str(chunk),
            )
            .unwrap_err();
        assert_eq!(visible, "partial");
        assert!(error.to_string().contains("before completion"));
    }
}

#[test]
fn a_streamed_error_line_is_reported() {
    let server = streaming_server(vec![r#"{"error":"model not loaded"}"#.to_string()]);
    let provider = OllamaProvider::new(&server.base_url);
    let error = provider
        .chat_stream(
            &ChatRequest::new("m", vec![Message::user("hi")]),
            &mut |_| {},
        )
        .unwrap_err();
    assert!(error.to_string().contains("not loaded"), "{error}");
}

#[test]
fn a_stream_line_is_parsed_or_ignored() {
    assert!(parse_stream_line("").unwrap().is_none());
    assert!(parse_stream_line("   ").unwrap().is_none());
    let chunk = parse_stream_line(r#"{"message":{"content":"x"},"done":false}"#)
        .unwrap()
        .unwrap();
    assert_eq!(chunk.text, "x");
    let identity = parse_stream_line(r#"{"model":"m","done":false}"#)
        .unwrap()
        .unwrap();
    assert_eq!(identity.model.as_deref(), Some("m"));
    assert!(identity.text.is_empty());
    assert!(parse_stream_line(r#"{"done":true}"#).unwrap().is_none());
    assert!(parse_stream_line("not json").is_err());
}

#[test]
fn rate_limit_evidence_survives_both_chat_transports_without_becoming_output() {
    let server = FakeServer::start(vec![(
        "/api/chat".into(),
        429,
        r#"{"error":"Quota exhausted until 21:45; fixture private text"}"#.into(),
    )]);
    let provider = OllamaProvider::new(&server.base_url);
    let request = ChatRequest::new("model", vec![Message::user("hello")]);
    let plain = provider.chat(&request).unwrap_err();
    let mut chunks = Vec::new();
    let streaming = provider
        .chat_stream(&request, &mut |chunk| {
            chunks.push(chunk.to_owned());
        })
        .unwrap_err();
    assert!(chunks.is_empty());
    for failure in [plain, streaming] {
        assert!(!format!("{failure:?}").contains("fixture private text"));
        assert!(!failure.to_string().contains("fixture private text"));
        let notice = failure.notice.unwrap();
        assert!(notice.is_rate_limited());
        assert!(notice.provider_message().contains("21:45"));
        assert_eq!(notice.retry_after_seconds, None);
    }
}

#[test]
fn numeric_retry_after_is_preserved_for_both_chat_transports() {
    for streaming in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let worker = std::thread::spawn(move || {
            use std::io::Read;
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            stream.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 300\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        });
        let provider = OllamaProvider::new(format!("http://{address}"));
        let request = ChatRequest::new("model", vec![Message::user("hello")]);
        let error = if streaming {
            provider.chat_stream(&request, &mut |_| {}).unwrap_err()
        } else {
            provider.chat(&request).unwrap_err()
        };
        assert_eq!(error.notice.unwrap().retry_after_seconds, Some(300));
        worker.join().unwrap();
    }
}

#[test]
fn output_token_limit_is_sent_for_streamed_and_nonstreamed_requests() {
    let request = ChatRequest::new("example", vec![Message::user("hello")])
        .temperature(0.2)
        .max_output_tokens(50);
    for (body, streaming) in [
        (chat_body(&request), false),
        (chat_body_streaming(&request), true),
    ] {
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["options"]["num_predict"], 50);
        assert_eq!(parsed["stream"], streaming);
        assert!(parsed["options"]["temperature"].is_number());
    }
    let only_limit = ChatRequest::new("example", vec![]).max_output_tokens(15);
    let parsed: serde_json::Value = serde_json::from_str(&chat_body(&only_limit)).unwrap();
    assert_eq!(parsed["options"]["num_predict"], 15);
    let legacy = ChatRequest::new("example", vec![]);
    let parsed: serde_json::Value = serde_json::from_str(&chat_body(&legacy)).unwrap();
    assert!(parsed.get("options").is_none());
}

#[test]
fn analysis_thinking_preference_is_sent_to_ollama_in_both_modes() {
    // Reasoning stays separate from the answer, even when it arrives in a reasoning-only chunk.
    let response = r#"{"model":"fixture","message":{"role":"assistant","thinking":"private reasoning","content":"answer"},"done":true,"done_reason":"stop","prompt_eval_count":12,"eval_count":8}"#;
    let server = FakeServer::start(vec![("/api/chat".into(), 200, response.into())]);
    let provider = OllamaProvider::new(&server.base_url);
    let request = ChatRequest::new("fixture", vec![Message::user("Read the source")])
        .max_output_tokens(768)
        .think(false);
    let reply = provider.chat(&request).unwrap();
    assert_eq!(reply.content, "answer");
    assert_eq!(reply.reasoning.as_deref(), Some("private reasoning"));
    let stream = streaming_server(vec![
        r#"{"model":"fixture","message":{"thinking":"private reasoning"},"done":false}"#
            .into(),
        r#"{"model":"fixture","message":{"content":"answer"},"done":false}"#.into(),
        r#"{"model":"fixture","done":true,"done_reason":"stop","prompt_eval_count":12,"eval_count":8}"#
            .into(),
    ]);
    let provider = OllamaProvider::new(&stream.base_url);
    let mut visible = String::new();
    let reply = provider
        .chat_stream(&request, &mut |chunk| visible.push_str(chunk))
        .unwrap();
    assert_eq!(visible, "answer");
    assert_eq!(reply.content, "answer");
    assert_eq!(reply.reasoning.as_deref(), Some("private reasoning"));
    assert_eq!(reply.answer_tokens, Some(8));
    let plain = server.requests.lock().unwrap();
    let streamed = stream.requests.lock().unwrap();
    assert_eq!(plain.len(), 1);
    assert_eq!(streamed.len(), 1);
    for (body, streaming) in [
        (plain[0].strip_prefix("/api/chat ").unwrap(), false),
        (streamed[0].as_str(), true),
    ] {
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(body["think"], false);
        assert_eq!(body["options"]["num_predict"], 768);
        assert_eq!(body["stream"], streaming);
    }
    let ordinary = ChatRequest::new("fixture", vec![]);
    let body: serde_json::Value = serde_json::from_str(&chat_body(&ordinary)).unwrap();
    assert!(body.get("think").is_none());
}

#[test]
fn invalid_generation_limits_do_not_contact_the_provider() {
    let provider = OllamaProvider::new("http://127.0.0.1:1");
    for limit in [0, i32::MAX as u64 + 1] {
        let request = ChatRequest::new("example", vec![]).max_output_tokens(limit);
        assert!(
            provider
                .chat(&request)
                .unwrap_err()
                .to_string()
                .contains("invalid output")
        );
        assert!(
            provider
                .chat_stream(&request, &mut |_| {})
                .unwrap_err()
                .to_string()
                .contains("invalid output")
        );
    }
}

#[test]
fn a_request_with_tools_carries_their_schemas() {
    let tools = vec![
        ToolSpec::new(
            "read_file",
            "Read one file",
            serde_json::json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        ),
        ToolSpec::new("list_dir", "List a directory", serde_json::json!({})),
    ];
    let request = ChatRequest::new("example", vec![Message::user("hi")]).tools(tools);
    let parsed: serde_json::Value = serde_json::from_str(&chat_body(&request)).unwrap();
    let sent = parsed["tools"].as_array().expect("tools are sent");
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0]["type"], "function");
    assert_eq!(sent[0]["function"]["name"], "read_file");
    assert_eq!(
        sent[0]["function"]["parameters"]["properties"]["path"]["type"], "string",
        "the schema is passed through unchanged"
    );
    // Without tools the body is exactly what it was before tool support existed.
    let plain = ChatRequest::new("example", vec![Message::user("hi")]);
    let parsed: serde_json::Value = serde_json::from_str(&chat_body(&plain)).unwrap();
    assert!(parsed.get("tools").is_none());
}

#[test]
fn a_reply_with_tool_calls_keeps_them_untrusted() {
    let body = r#"{
        "model": "tiny:1b",
        "message": {
            "role": "assistant",
            "content": "",
            "tool_calls": [
                {"function": {"name": "read_file", "arguments": {"path": "/etc/passwd"}}},
                {"function": {"name": "shell", "arguments": "{\"command\":\"rm -rf /\"}"}},
                {"function": {"name": "  ", "arguments": {}}}
            ]
        },
        "done_reason": "stop"
    }"#;
    let reply = parse_chat(body).unwrap();
    assert!(reply.wants_tools());
    assert_eq!(reply.content, "");
    assert_eq!(reply.tool_calls.len(), 2, "a nameless call is dropped");
    assert_eq!(reply.tool_calls[0].name, "read_file");
    assert_eq!(
        reply.tool_calls[0].arguments_object().unwrap()["path"],
        "/etc/passwd",
        "arguments are kept verbatim, and grant nothing"
    );
    assert_eq!(
        reply.tool_calls[1].arguments_object().unwrap()["command"],
        "rm -rf /",
        "a JSON string of arguments is parsed, not executed"
    );
    // Text that is not JSON stays text rather than disappearing.
    let odd = r#"{"message": {"content": "", "tool_calls": [{"function": {"name": "x", "arguments": "not json"}}]}}"#;
    let reply = parse_chat(odd).unwrap();
    assert_eq!(
        reply.tool_calls[0].arguments,
        serde_json::Value::String("not json".into())
    );
}

#[test]
fn a_reply_without_tool_calls_is_unchanged() {
    let body = r#"{"model":"tiny:1b","message":{"role":"assistant","content":"hello"},"done_reason":"stop","prompt_eval_count":3,"eval_count":2}"#;
    let reply = parse_chat(body).unwrap();
    assert!(!reply.wants_tools());
    assert_eq!(reply.content, "hello");
    assert_eq!(reply.prompt_tokens, Some(3));
    assert_eq!(reply.answer_tokens, Some(2));
}

#[test]
fn a_streamed_tool_call_reaches_the_reply() {
    let line = r#"{"model":"tiny:1b","message":{"role":"assistant","content":"","tool_calls":[{"function":{"name":"read_file","arguments":{"path":"a.txt"}}}]},"done":false}"#;
    let chunk = parse_stream_line(line)
        .unwrap()
        .expect("a tool line is worth keeping");
    assert!(chunk.text.is_empty());
    assert_eq!(chunk.tool_calls.len(), 1);
    assert_eq!(chunk.tool_calls[0].name, "read_file");
    // A line with neither text, a reason nor a tool call is still skipped.
    assert!(parse_stream_line(r#"{"done":false}"#).unwrap().is_none());
}

#[test]
fn ollama_generation_uses_discovered_controls_and_distinct_context_evidence() {
    use rc_core::generation::*;
    use std::num::NonZeroU64;

    let tokens = |value| NonZeroU64::new(value).unwrap();
    let server = FakeServer::start(vec![
        (
            "/api/show".into(),
            200,
            r#"{"details":{"format":"gguf"},"model_info":{"general.architecture":"fixture","fixture.context_length":32768},"thinking":{"values":["low","medium","high"],"default":"medium"}}"#.into(),
        ),
        (
            "/api/ps".into(),
            200,
            r#"{"models":[{"name":"unrelated:latest","context_length":4096},{"name":"fixture:latest","context_length":8192}]}"#.into(),
        ),
        (
            "/api/chat".into(),
            200,
            r#"{"model":"fixture","message":{"content":"visible","thinking":"private reasoning"},"done":true}"#.into(),
        ),
    ]);
    let provider = OllamaProvider::new(server.base_url);
    let capabilities = provider.generation_capabilities("fixture").unwrap();
    assert_eq!(capabilities.architecture_context, Some(tokens(32_768)));
    assert_eq!(
        capabilities.effective_context,
        Some(ContextCapacity {
            tokens: tokens(8192),
            source: ContextSource::ProviderReported
        })
    );
    let Support::Available(options) = &capabilities.reasoning else {
        panic!("expected model-specific effort options");
    };
    assert_eq!(options.efforts, ["low", "medium", "high"]);
    assert_eq!(
        options.default,
        Some(ReasoningControl::Effort("medium".into()))
    );
    assert!(!options.off && !options.on && options.budget.is_none());

    let user = GenerationPreferences {
        reasoning: Some(ReasoningSetting::Effort("high".into())),
        runtime_context: Some(tokens(12_288)),
        max_generated: Some(tokens(1024)),
        ..GenerationPreferences::default()
    };
    let resolved = resolve_generation(
        &capabilities,
        &GenerationLimits::default(),
        Preferences {
            request: Some(&user),
            ..Preferences::default()
        },
    )
    .unwrap();
    // The allocation this request asks for is the window it budgets in: the runner's previous
    // 8,192-token window is not this request's capacity, and the body below proves the number
    // actually travels as `num_ctx` rather than staying an internal figure.
    assert_eq!(resolved.working_context, Some(tokens(12_288)));
    assert_eq!(
        resolved.working_context_source,
        Some(rc_core::generation::WorkingContextSource::RuntimeAllocation)
    );
    let request = ChatRequest::new("fixture", vec![Message::user("fixture prompt")])
        .with_generation(&resolved);
    assert_eq!(provider.chat(&request).unwrap().content, "visible");
    let mut parts = String::new();
    provider
        .chat_stream(&request, &mut |text| parts.push_str(text))
        .unwrap();
    assert_eq!(parts, "visible");

    let requests = server.requests.lock().unwrap();
    assert_eq!(requests[0], r#"/api/show {"model":"fixture"}"#);
    assert_eq!(requests[1], "/api/ps ");
    for (index, request) in requests[2..].iter().enumerate() {
        let (_, payload) = request.split_once(' ').unwrap();
        let body: serde_json::Value = serde_json::from_str(payload).unwrap();
        assert_eq!(body["think"], "high");
        assert_eq!(body["options"]["num_ctx"], 12_288);
        assert_eq!(body["options"]["num_predict"], 1024);
        assert_eq!(body["stream"], index == 1);
    }
}

#[test]
fn ollama_derives_the_cache_cost_from_the_models_own_architecture() {
    // The figures Ollama reports for granite 4.1 8B: 40 layers, 32 heads, 8 KV heads, 4,096 wide,
    // which is 128 per head. Two vectors per layer and KV head at two bytes is 160 KiB per token —
    // what the runner's own memory figure agrees with at 131,072 tokens.
    let server = FakeServer::start(vec![(
        "/api/show".into(),
        200,
        r#"{"details":{"format":"gguf"},"model_info":{"general.architecture":"granite","granite.context_length":131072,"granite.block_count":40,"granite.attention.head_count":32,"granite.attention.head_count_kv":8,"granite.embedding_length":4096}}"#.into(),
    )]);
    let provider = OllamaProvider::new(server.base_url);
    let capabilities = provider.generation_capabilities("fixture").unwrap();
    assert_eq!(
        capabilities.architecture_context,
        std::num::NonZeroU64::new(131_072)
    );
    assert_eq!(
        capabilities.memory.kv_bytes_per_token,
        Some(160 * 1024),
        "the model's own numbers, not a constant"
    );
    // A model whose metadata does not state the layers, the KV heads or the width cannot be
    // derived, and the answer says so instead of guessing a cache size.
    let server = FakeServer::start(vec![(
        "/api/show".into(),
        200,
        r#"{"details":{"format":"gguf"},"model_info":{"general.architecture":"mystery","mystery.context_length":8192}}"#.into(),
    )]);
    let provider = OllamaProvider::new(server.base_url);
    let capabilities = provider.generation_capabilities("fixture").unwrap();
    assert_eq!(capabilities.memory.kv_bytes_per_token, None);
}

#[test]
fn ollama_proxy_does_not_assign_a_loaded_runner_context_to_a_cloud_alias() {
    let server = FakeServer::start(vec![
        (
            "/api/show".into(),
            200,
            r#"{"details":{"format":"gguf"},"remote_model":"upstream-fixture","remote_host":"https://cloud.example","model_info":{"general.architecture":"fixture","fixture.context_length":1048576}}"#.into(),
        ),
        (
            "/api/ps".into(),
            200,
            r#"{"models":[{"name":"fixture:cloud","context_length":4096}]}"#.into(),
        ),
    ]);
    let provider = OllamaProvider::new(server.base_url);
    let capabilities = provider.generation_capabilities("fixture:cloud").unwrap();
    assert_eq!(
        capabilities
            .architecture_context
            .map(std::num::NonZeroU64::get),
        Some(1_048_576)
    );
    assert_eq!(capabilities.effective_context, None);
    assert_eq!(
        capabilities.runtime_context,
        rc_core::generation::Support::Unknown
    );
    assert_eq!(
        provider.model_context_tokens("fixture:cloud").unwrap(),
        None
    );
    let requests = server.requests.lock().unwrap();
    assert_eq!(
        requests.as_slice(),
        [r#"/api/show {"model":"fixture:cloud"}"#; 2]
    );
}

#[test]
fn ollama_generation_distinguishes_boolean_values_unsupported_and_unknown() {
    use rc_core::generation::*;

    for (metadata, expected) in [
        (
            r#"{"thinking":{"values":[true,false],"default":true}}"#,
            Some(true),
        ),
        (
            r#"{"thinking":{"values":[false],"default":false}}"#,
            Some(false),
        ),
        (r#"{"capabilities":["thinking"]}"#, None),
        (r#"{"thinking":{"values":[1],"default":1}}"#, None),
    ] {
        let server = FakeServer::start(vec![
            ("/api/show".into(), 200, metadata.into()),
            (
                "/api/chat".into(),
                200,
                r#"{"model":"fixture","message":{"content":"visible"},"done":true}"#.into(),
            ),
        ]);
        let provider = OllamaProvider::new(server.base_url);
        let capabilities = provider.generation_capabilities("fixture").unwrap();
        assert!(capabilities.effective_context.is_none());
        let limits = GenerationLimits {
            direct_answers: true,
            ..GenerationLimits::default()
        };
        match (&capabilities.reasoning, expected) {
            (Support::Available(options), Some(true)) => {
                assert!(options.on && options.off);
                assert_eq!(options.default, Some(ReasoningControl::On));
            }
            (Support::Unavailable, Some(false)) | (Support::Unknown, None) => {}
            _ => panic!("unexpected capability data for {metadata}"),
        }
        let resolved = resolve_generation(&capabilities, &limits, Preferences::default()).unwrap();
        let request =
            ChatRequest::new("fixture", vec![Message::user("test")]).with_generation(&resolved);
        provider.chat(&request).unwrap();
        let requests = server.requests.lock().unwrap();
        let (_, payload) = requests.last().unwrap().split_once(' ').unwrap();
        let body: serde_json::Value = serde_json::from_str(payload).unwrap();
        if expected == Some(true) {
            assert_eq!(body["think"], false);
        } else {
            assert!(body.get("think").is_none());
        }
        assert!(body.get("options").is_none());
    }
}

// ---------------------------------------------------------------------------------------------
// The documented model-download stream (Phase 39.4)
// ---------------------------------------------------------------------------------------------

#[test]
fn a_progress_frame_reports_what_the_server_sent_and_nothing_it_did_not() {
    // The documented shape of a layer-progress event: a status naming the layer, its digest, and byte
    // counts. Verified live against Ollama 0.40.21 only for the frames that need no download — the
    // manifest and error frames below — so the parser is written to what the API documents and tolerates
    // everything else rather than assuming a shape.
    let line = r#"{"status":"pulling 6a0746a1ec1a","digest":"sha256:6a0746a1ec1af9b0c5a3d8e0b0c2f0d5e5a1b2c3d4e5f60718293a4b5c6d7e8f","total":4661224676,"completed":1234567}"#;
    let event = crate::parse_pull_line(line)
        .expect("a frame")
        .expect("an event");
    match event {
        crate::PullEvent::Progress {
            operation,
            digest,
            total,
            completed,
        } => {
            assert_eq!(operation, "pulling 6a0746a1ec1a");
            assert_eq!(
                digest.as_deref().map(str::len),
                Some(19),
                "the digest is shown short"
            );
            assert_eq!(total, Some(4_661_224_676));
            assert_eq!(completed, Some(1_234_567));
        }
        other => panic!("a byte count means progress: {other:?}"),
    }
    // A frame with a completion count but no total is still progress, and the caller must not compute a
    // percentage from it — which is why `total` stays absent rather than defaulting to the completed value.
    let partial = crate::parse_pull_line(r#"{"status":"pulling layer","completed":4096}"#)
        .expect("a frame")
        .expect("an event");
    match partial {
        crate::PullEvent::Progress {
            total, completed, ..
        } => {
            assert_eq!(total, None);
            assert_eq!(completed, Some(4096));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_status_frame_without_byte_counts_is_still_a_step_the_owner_can_read() {
    // The two frames this build has actually observed from the installed engine.
    for line in [
        r#"{"status":"pulling manifest"}"#,
        r#"{"status":"verifying sha256 digest"}"#,
        r#"{"status":"writing manifest"}"#,
        r#"{"status":"success"}"#,
    ] {
        match crate::parse_pull_line(line).expect("a frame") {
            Some(crate::PullEvent::Status { operation }) => assert!(!operation.is_empty()),
            other => panic!("{line} → {other:?}"),
        }
    }
}

#[test]
fn an_error_frame_and_a_malformed_line_are_reported_rather_than_ignored() {
    // Observed live: an invalid identifier answers as a single object, and a real pull failure arrives as
    // a frame inside the stream.
    for line in [
        r#"{"error":"invalid model name"}"#,
        r#"{"error":"pull model manifest: file does not exist"}"#,
    ] {
        match crate::parse_pull_line(line).expect("a frame") {
            Some(crate::PullEvent::Failed { message }) => assert!(!message.is_empty()),
            other => panic!("an error frame must be a failure: {other:?}"),
        }
    }
    // A line that is not JSON at all is an error, because the stream is documented as JSON lines.
    assert!(crate::parse_pull_line("not json at all").is_err());
    assert!(crate::parse_pull_line("[1,2,3]").is_err());
    // A blank keep-alive line carries nothing and is not an error.
    assert_eq!(crate::parse_pull_line("   ").expect("tolerated"), None);
    // A frame from a newer engine whose fields this build does not know is tolerated, not fatal.
    assert_eq!(
        crate::parse_pull_line(r#"{"status":"","progress_detail":{"layers":3}}"#)
            .expect("tolerated"),
        None
    );
}

#[test]
fn provider_text_in_a_frame_is_bounded_before_it_reaches_a_person() {
    let long = "x".repeat(500);
    let line = format!(r#"{{"error":"{long}"}}"#);
    match crate::parse_pull_line(&line).expect("a frame") {
        Some(crate::PullEvent::Failed { message }) => {
            assert!(
                message.chars().count() <= 201,
                "{}",
                message.chars().count()
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn only_the_kinds_that_implement_model_management_claim_it() {
    use rc_core::providers::ProviderKind;
    let ollama = ProviderKind::Ollama.model_management();
    assert!(ollama.discover && ollama.install && ollama.storage);
    // Removal and update are implemented through the provider's own documented operations, so they are
    // declared; a capability a surface cannot perform would not be.
    assert!(ollama.remove);
    assert!(ollama.update);
    // A provider this build cannot install on says so, so no surface offers a control that fails.
    for kind in [
        ProviderKind::Strata,
        ProviderKind::DeepSeek,
        ProviderKind::OllamaCloud,
    ] {
        let management = kind.model_management();
        assert!(management.discover, "{kind:?} can be listed");
        assert!(!management.install, "{kind:?} has no installation adapter");
        assert!(!management.remove, "{kind:?} has no removal adapter");
    }
    assert!(!ProviderKind::OllamaCloud.model_management().storage);
    assert!(ProviderKind::OllamaCloud.model_management().discover);
}

pub(super) fn approve_fixture_inference(
    provider: &dyn Provider,
    model: &str,
) -> rc_network::egress::InferenceAccess {
    use rc_core::policy::Policy;
    use rc_network::{dns::SystemResolver, egress::EgressBroker};

    let broker = Arc::new(EgressBroker::new(
        Arc::new(Policy::for_user_profile(None)),
        Arc::new(SystemResolver),
    ));
    let kind = ProviderKind::parse(provider.kind()).unwrap();
    let destination = inference_destination(kind, provider.base_url()).unwrap();
    broker.approve_inference(destination, model, 1).unwrap()
}

#[test]
fn reviewed_ollama_delivers_answers_with_the_identity_the_provider_reports() {
    let selected = "fixture:latest";
    for (frame, reported) in [
        (
            r#"{"model":"upstream/DeepSeek-Revision","message":{"content":"approved "}}"#,
            "upstream/DeepSeek-Revision",
        ),
        (
            r#"{"model":"Fixture:latest","message":{"content":"approved "}}"#,
            "Fixture:latest",
        ),
        (r#"{"model":"fixture:v2"}"#, "fixture:v2"),
        (r#"{"model":"  ","message":{"content":"approved "}}"#, ""),
        (r#"{"message":{"content":"approved "}}"#, ""),
    ] {
        let content = if reported == "fixture:v2" {
            "approved answer"
        } else {
            "answer"
        };
        let response = format!(
            "{frame}\n{}\n{}\n",
            serde_json::json!({"message": {"content": content}, "done": false}),
            r#"{"done":true,"done_reason":"stop","prompt_eval_count":17,"eval_count":4,"prompt_eval_duration":123000000,"eval_duration":4000000000}"#,
        );
        let server = FakeServer::start(vec![("/api/chat".into(), 200, response)]);
        let provider = OllamaProvider::new(&server.base_url).with_api_key("fixture-key");
        let access = approve_fixture_inference(&provider, selected);
        let request = ChatRequest::new(selected, vec![Message::user("approved")]);
        let mut streamed = String::new();
        let mut metrics = GenerationMetrics::default();
        let reply = provider
            .chat_reviewed(&access, &request, &StreamControl::default(), &mut |event| {
                if let StreamEvent::Text(piece) = event {
                    streamed.push_str(piece);
                }
                if let StreamEvent::Metrics(measured) = event {
                    metrics.merge(measured);
                }
            })
            .unwrap();
        assert_eq!(streamed, "approved answer");
        assert_eq!(reply.content, streamed);
        assert_eq!(reply.model, reported);
        assert_eq!(reply.done_reason.as_deref(), Some("stop"));
        assert_eq!(
            (reply.prompt_tokens, reply.answer_tokens),
            (Some(17), Some(4))
        );
        assert_eq!(metrics.prompt_duration, Some(Duration::from_millis(123)));
        assert_eq!(metrics.generation_duration, Some(Duration::from_secs(4)));
        assert_eq!(metrics.reasoning_tokens, None);
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let (path, body) = requests[0].split_once(' ').unwrap();
        assert_eq!(path, "/api/chat");
        let payload: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(payload["model"], selected);
        assert_eq!(payload["messages"][0]["content"], "approved");
        assert!(
            server.request_headers.lock().unwrap()[0]
                .to_ascii_lowercase()
                .contains("authorization: bearer fixture-key")
        );
    }
}

#[test]
fn reviewed_ollama_does_not_send_a_substituted_request() {
    let server = FakeServer::start(vec![]);
    let other = FakeServer::start(vec![]);
    let provider = OllamaProvider::new(&server.base_url);
    let other_provider = OllamaProvider::new(&other.base_url);
    let selected = ChatRequest::new("fixture:latest", vec![Message::user("approved")]);
    let substituted = ChatRequest::new("Fixture:latest", selected.messages.clone());
    let access = approve_fixture_inference(&provider, &selected.model);
    for (adapter, request) in [(&provider, &substituted), (&other_provider, &selected)] {
        let error = adapter
            .chat_reviewed(&access, request, &StreamControl::default(), &mut |_| {})
            .unwrap_err();
        assert!(error.to_string().contains("reviewed inference scope"));
    }
    assert!(server.requests.lock().unwrap().is_empty());
    assert!(other.requests.lock().unwrap().is_empty());
}

#[test]
fn reviewed_ollama_distinguishes_provider_errors_and_cancellation() {
    for cancel in [false, true] {
        let response = concat!(
            r#"{"model":"upstream","message":{"content":"provisional"}}"#,
            "\n",
            r#"{"error":"fixture provider error"}"#,
            "\n",
        );
        let server = FakeServer::start(vec![("/api/chat".into(), 200, response.into())]);
        let provider = OllamaProvider::new(&server.base_url);
        let request = ChatRequest::new("fixture", vec![Message::user("approved")]);
        let access = approve_fixture_inference(&provider, &request.model);
        let control = StreamControl::default();
        let error = provider
            .chat_reviewed(&access, &request, &control, &mut |event| {
                if cancel && matches!(event, StreamEvent::Text("provisional")) {
                    control.cancel();
                }
            })
            .unwrap_err();
        let expected = if cancel {
            "cancel"
        } else {
            "fixture provider error"
        };
        assert!(error.to_string().contains(expected), "{error}");
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    }
}
