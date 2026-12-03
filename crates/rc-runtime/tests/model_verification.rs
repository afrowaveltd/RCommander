use rc_core::config::Agent;
use rc_core::model_catalog::{Capability, ModelProfile, QuotaPeriod, QuotaWindow, TokenQuota};
use rc_core::providers::ProviderConnection;
use rc_core::quota::{QuotaLedger, Remaining};
use rc_llm::{
    ChatReply, ChatRequest, LlmError, Model, ModelDetails, OllamaProvider, Provider, StreamControl,
};
use rc_runtime::model_verification::{
    Progress, Run, VerificationError, VerificationGate, list_models, test_highlighted,
};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn ollama(delay: Duration) -> (OllamaProvider, std::thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let mut paths = Vec::new();
        for _ in 0..3 {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let path = line.split_whitespace().nth(1).unwrap().to_string();
            paths.push(path.clone());
            let mut length = 0;
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.strip_prefix("Content-Length: ") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut request_body = vec![0; length];
            reader.read_exact(&mut request_body).unwrap();
            let body = match path.as_str() {
                "/api/show" => r#"{"capabilities":["completion"],"details":{"format":"gguf"}}"#,
                "/api/ps" => r#"{"models":[]}"#,
                "/api/chat" => {
                    assert!(
                        String::from_utf8(request_body)
                            .unwrap()
                            .contains("fixture:latest")
                    );
                    std::thread::sleep(delay);
                    "{\"model\":\"fixture:latest\",\"message\":{\"content\":\"OK\"},\"done\":true,\"done_reason\":\"stop\"}\n"
                }
                other => panic!("unexpected request {other}"),
            };
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
        paths
    });
    (
        OllamaProvider::new(format!("http://{address}"))
            .with_timeout(Duration::from_millis(100))
            .with_generation_timeout(Duration::from_secs(1)),
        server,
    )
}

#[test]
fn streamed_cold_generation_has_its_own_wait_and_a_real_deadline() {
    for (wait, expected) in [
        (Duration::from_secs(2), Ok("OK".to_string())),
        (Duration::from_millis(70), Err(VerificationError::TimedOut)),
    ] {
        let (provider, server) = ollama(Duration::from_millis(230));
        let mut events = Vec::new();
        let result = test_highlighted(
            &provider,
            &Agent::default(),
            "fixture:latest",
            None,
            100,
            &mut Run {
                control: &StreamControl::default(),
                response_wait: wait,
                progress: &mut |event| events.push(event),
            },
        );
        assert_eq!(result.map(|result| result.reply.content), expected);
        assert!(events.contains(&Progress::Waiting {
            loaded: Some(false)
        }));
        assert_eq!(events.contains(&Progress::Generating), expected.is_ok());
        assert_eq!(
            server.join().unwrap(),
            ["/api/show", "/api/ps", "/api/chat"]
        );
    }
}

#[derive(Debug)]
struct Offline;

impl Provider for Offline {
    fn kind(&self) -> &'static str {
        "ollama"
    }
    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }
    fn list_models(&self) -> Result<Vec<Model>, LlmError> {
        Err(LlmError::new("fixture is down"))
    }
    fn model_details(&self, _: &str) -> Result<Option<ModelDetails>, LlmError> {
        Err(LlmError::new("fixture is down"))
    }
    fn chat(&self, _: &ChatRequest) -> Result<ChatReply, LlmError> {
        panic!("no generation")
    }
}

#[test]
fn unavailable_inspection_is_distinct_from_a_generation_failure() {
    assert_eq!(
        list_models(&Offline),
        Err(VerificationError::ProviderUnavailable)
    );
    let result = test_highlighted(
        &Offline,
        &Agent::default(),
        "missing",
        None,
        100,
        &mut Run {
            control: &StreamControl::default(),
            response_wait: Duration::from_secs(1),
            progress: &mut |_| {},
        },
    );
    assert_eq!(result.unwrap_err(), VerificationError::ProviderUnavailable);
}

#[test]
fn cancellation_does_not_release_the_gate_until_the_worker_exits() {
    let gate = VerificationGate::default();
    let (started, ready) = mpsc::channel();
    let (release, stop) = mpsc::channel();
    let task = gate
        .start(Duration::from_secs(1), move |run| {
            started.send(()).unwrap();
            stop.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(run.control.is_cancelled());
            Ok::<_, VerificationError>(())
        })
        .unwrap();
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    task.cancel();
    assert_eq!(
        gate.start(Duration::from_secs(1), |_| Ok::<_, VerificationError>(()))
            .unwrap_err(),
        VerificationError::Busy
    );
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let result = loop {
        if let Some(result) = task.poll() {
            break result;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(result, Err(VerificationError::Cancelled));
    assert!(!gate.is_busy());
}

#[test]
fn a_disconnected_worker_has_a_terminal_result() {
    let gate = VerificationGate::default();
    let task = gate
        .start::<(), VerificationError>(Duration::from_secs(1), |_| panic!("fixture disconnect"))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(result) = task.poll() {
            assert_eq!(result, Err(VerificationError::Interrupted));
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!gate.is_busy());
}

#[derive(Debug)]
struct CountingProvider {
    endpoint: &'static str,
    text: &'static str,
    calls: std::sync::atomic::AtomicUsize,
}

impl Provider for CountingProvider {
    fn kind(&self) -> &'static str {
        "ollama"
    }
    fn base_url(&self) -> &str {
        self.endpoint
    }
    fn list_models(&self) -> Result<Vec<Model>, LlmError> {
        Ok(Vec::new())
    }
    fn model_details(&self, _: &str) -> Result<Option<ModelDetails>, LlmError> {
        Ok(Some(ModelDetails {
            local_weights: true,
            capabilities: vec!["completion".into()],
        }))
    }
    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(request.model, "fixture:latest");
        Ok(ChatReply {
            model: "untrusted-name".into(),
            content: self.text.into(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(4),
            answer_tokens: Some(1),
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }
}

fn test(
    provider: &CountingProvider,
    agent: &Agent,
    ledger: Option<&mut QuotaLedger>,
) -> Result<rc_runtime::model_verification::VerifiedReply, VerificationError> {
    test_highlighted(
        provider,
        agent,
        "fixture:latest",
        ledger,
        100,
        &mut Run {
            control: &StreamControl::default(),
            response_wait: Duration::from_secs(1),
            progress: &mut |_| {},
        },
    )
}

#[test]
fn disabled_ambiguous_or_remote_bindings_perform_zero_generation() {
    let mut provider = CountingProvider {
        endpoint: "http://fixture.invalid",
        text: "OK",
        calls: Default::default(),
    };
    let mut agent = Agent::default();
    assert_eq!(
        test(&provider, &agent, None).unwrap_err(),
        VerificationError::RemoteDenied
    );
    provider.endpoint = "http://127.0.0.1:11434";
    let mut connection = ProviderConnection::new("first", provider.endpoint);
    connection.enabled = false;
    agent.model_catalog.connections.push(connection);
    assert_eq!(
        test(&provider, &agent, None).unwrap_err(),
        VerificationError::DisabledConnection
    );
    agent.model_catalog.connections[0].enabled = true;
    agent.model_catalog.models.push(ModelProfile {
        id: "installed".into(),
        connection_id: "first".into(),
        model_id: "fixture:latest".into(),
        local: true,
        ..ModelProfile::default()
    });
    assert_eq!(
        test(&provider, &agent, None).unwrap_err(),
        VerificationError::DisabledModel
    );
    agent
        .model_catalog
        .connections
        .push(ProviderConnection::new("second", provider.endpoint));
    assert_eq!(
        test(&provider, &agent, None).unwrap_err(),
        VerificationError::AmbiguousConnection
    );
    assert_eq!(provider.calls.load(std::sync::atomic::Ordering::Relaxed), 0);
}

#[test]
fn an_authorized_legacy_https_probe_does_not_add_a_catalogue_endpoint() {
    let provider = CountingProvider {
        endpoint: "https://fixture.invalid",
        text: "OK",
        calls: Default::default(),
    };
    let mut agent = Agent {
        allow_remote_models: true,
        ..Agent::default()
    };
    let answer = test(&provider, &agent, None).unwrap();
    assert_eq!(answer.reply.content, "OK");
    assert!(answer.receipt.is_none());
    assert!(agent.model_catalog.is_empty());
    // `https` is a transported scheme, so registering that endpoint is legitimate and the
    // probe still answers through the legacy path without inventing a catalogue endpoint.
    agent
        .model_catalog
        .connections
        .push(ProviderConnection::new("registered", provider.endpoint));
    assert_eq!(test(&provider, &agent, None).unwrap().reply.content, "OK");
    assert!(agent.model_catalog.models.is_empty());
    assert_eq!(provider.calls.load(std::sync::atomic::Ordering::Relaxed), 2);
    // An endpoint the shared transport cannot dial is refused before any generation, so a
    // probe can never become the path that reaches an unsupported destination.
    let unsupported = CountingProvider {
        endpoint: "ftp://fixture.invalid",
        text: "OK",
        calls: Default::default(),
    };
    assert_eq!(
        test(&unsupported, &agent, None).unwrap_err(),
        VerificationError::UnsupportedEndpoint
    );
    assert_eq!(
        unsupported.calls.load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

#[test]
fn empty_metered_answers_record_usage_and_are_never_success() {
    let provider = CountingProvider {
        endpoint: "http://127.0.0.1:11434",
        text: " \t",
        calls: Default::default(),
    };
    let mut agent = Agent::default();
    agent
        .model_catalog
        .connections
        .push(ProviderConnection::new("home", provider.endpoint));
    agent.model_catalog.models.push(ModelProfile {
        id: "installed".into(),
        connection_id: "home".into(),
        model_id: "fixture:latest".into(),
        local: true,
        enabled: true,
        max_output_tokens: Some(40),
        capabilities: [Capability::Text].into_iter().collect(),
        quota_ids: vec!["local".into()],
        ..ModelProfile::default()
    });
    agent.model_catalog.quotas.push(TokenQuota {
        id: "local".into(),
        tokens: 100,
        period: QuotaPeriod::Hour,
        window: QuotaWindow::Rolling,
    });
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = QuotaLedger::load_in(dir.path(), &agent.model_catalog).unwrap();
    assert_eq!(
        test(&provider, &agent, Some(&mut ledger)).unwrap_err(),
        VerificationError::EmptyResponse
    );
    let ledger = QuotaLedger::load_in(dir.path(), &agent.model_catalog).unwrap();
    assert!(matches!(
        ledger.remaining("local", 100),
        Remaining::Known { tokens: 95, .. }
    ));
    assert_eq!(provider.calls.load(std::sync::atomic::Ordering::Relaxed), 1);
}
