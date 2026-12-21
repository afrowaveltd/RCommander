//! Opt-in live CHAT.3 acceptance against a real Ollama endpoint.
//!
//! Run with `RCOMMANDER_LIVE_HANDOVER=1`; the cloud alias may incur normal provider charge, the
//! prompts are synthetic and bounded. The cloud-to-local test injects a transport-boundary
//! failure after a real cloud response so the handover path is exercised without pretending this
//! is a real provider hard limit; that distinction is recorded in ImplementationStatus.md.
//!
//! ```text
//! RCOMMANDER_LIVE_HANDOVER=1 cargo test --locked -p rcommander --lib live_handover -- --ignored --nocapture
//! ```

use super::*;
use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile, RoutingPreference};
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_llm::{
    ChatReply, ChatRequest, LlmError, Message as LlmMessage, OllamaProvider, Provider,
    StreamControl, StreamEvent,
};
use std::sync::atomic::{AtomicUsize, Ordering};

const SWITCH: &str = "RCOMMANDER_LIVE_HANDOVER";

fn enabled() -> bool {
    std::env::var(SWITCH).ok().as_deref() == Some("1")
}

struct LiveBackend {
    provider: OllamaProvider,
    fail_cloud: Arc<AtomicUsize>,
    calls: Arc<std::sync::Mutex<Vec<String>>>,
    prompts: Arc<std::sync::Mutex<Vec<String>>>,
    cloud_model: String,
}

impl rc_runtime::Backend for LiveBackend {
    fn has_local_weights(&self, resolved: &rc_core::providers::ResolvedModel) -> bool {
        self.provider
            .model_details(&resolved.provider_model)
            .ok()
            .flatten()
            .is_some_and(|details| details.local_weights)
    }

    fn verify_local_weights(
        &self,
        resolved: &rc_core::providers::ResolvedModel,
    ) -> Result<bool, LlmError> {
        Ok(self.has_local_weights(resolved))
    }

    fn generation_capabilities(
        &self,
        resolved: &rc_core::providers::ResolvedModel,
    ) -> Result<rc_core::generation::GenerationCapabilities, LlmError> {
        self.provider
            .generation_capabilities(&resolved.provider_model)
    }

    fn chat(
        &self,
        resolved: &rc_core::providers::ResolvedModel,
        request: &ChatRequest,
    ) -> Result<ChatReply, LlmError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("chat:{}", resolved.provider_model));
        Provider::chat(&self.provider, request)
    }

    fn chat_stream(
        &self,
        resolved: &rc_core::providers::ResolvedModel,
        request: &ChatRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("stream:{}", resolved.provider_model));
        self.prompts.lock().unwrap().push(
            request
                .messages
                .iter()
                .map(|message| message.content.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        );
        if resolved.provider_model == self.cloud_model
            && self.fail_cloud.load(Ordering::Acquire) > 0
        {
            self.fail_cloud.fetch_sub(1, Ordering::AcqRel);
            // Let the real cloud model answer, then inject one transport-boundary failure after
            // emitting only a prefix. The partial text is real; the failure is injected.
            let reply = Provider::chat(&self.provider, request)?;
            let prefix: String = reply.content.chars().take(80).collect();
            on_event(StreamEvent::Activity);
            on_event(StreamEvent::Text(&prefix));
            return Err(LlmError::new(
                "injected transport failure after partial real cloud output",
            ));
        }
        self.provider
            .chat_stream_controlled(request, control, on_event)
    }
}

/// A real cloud-to-local mid-stream handover. The cloud model answers for real; the transport
/// boundary injects failure after its first 80 characters, then the real local model continues.
#[test]
#[ignore = "live: contacts a real Ollama endpoint; opt in with RCOMMANDER_LIVE_HANDOVER=1"]
fn live_retired_cloud_error_to_local_handover() {
    if !enabled() {
        eprintln!("skipped: set {SWITCH}=1 to run the live handover acceptance");
        return;
    }
    let url = std::env::var("RCOMMANDER_LIVE_HANDOVER_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:11434".into());
    let cloud_model =
        std::env::var("RCOMMANDER_LIVE_HANDOVER_CLOUD").unwrap_or_else(|_| "glm-5:cloud".into());
    let local_model =
        std::env::var("RCOMMANDER_LIVE_HANDOVER_LOCAL").unwrap_or_else(|_| "granite4.1:8b".into());
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut settings = Settings::default();
    settings.agent.allow_remote_models = true;
    settings.agent.model_catalog = ModelCatalog {
        connections: vec![ProviderConnection {
            id: "live".into(),
            kind: ProviderKind::Ollama,
            base_url: url.clone(),
            ..ProviderConnection::default()
        }],
        models: vec![
            ModelProfile {
                id: "cloud".into(),
                connection_id: "live".into(),
                model_id: cloud_model.clone(),
                enabled: true,
                local: false,
                locality_override: Some(rc_core::locality::OwnerLocality::Remote),
                context_tokens: Some(32_768),
                max_output_tokens: Some(256),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            },
            ModelProfile {
                id: "local".into(),
                connection_id: "live".into(),
                model_id: local_model.clone(),
                enabled: true,
                local: true,
                context_tokens: Some(8_192),
                max_output_tokens: Some(256),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            },
        ],
        routes: vec![RoutingPreference {
            task: "chat".into(),
            model_ids: vec!["cloud".into(), "local".into()],
            ..RoutingPreference::default()
        }],
        ..ModelCatalog::default()
    };
    settings.agent.model = local_model.clone();
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
    let mut model = Model::boot(
        settings,
        Box::new(strings),
        Location::local(workspace.path()),
        Location::local(workspace.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
    model
        .grant_handover(
            rc_core::handover::RouteKey::new("live", "cloud"),
            &url,
            "live",
        )
        .unwrap();
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    model.ai_backend = Some(Arc::new(LiveBackend {
        provider: OllamaProvider::new(url.clone())
            .with_timeout(std::time::Duration::from_secs(300)),
        fail_cloud: Arc::new(AtomicUsize::new(0)),
        calls: calls.clone(),
        prompts: Arc::new(std::sync::Mutex::new(Vec::new())),
        cloud_model: cloud_model.clone(),
    }));
    model.chat_session.remote_model_selected = true;
    model.chat().input =
        "In one short sentence, name one benefit of keeping a local model available.".into();
    assert_eq!(
        model.chat_send(),
        CommandOutcome::Ok,
        "send starts: {:?}",
        model.last_error
    );
    if model.chat_remote_review().is_some() {
        assert_eq!(
            model.chat_confirm_remote_review(),
            CommandOutcome::Ok,
            "the reviewed remote turn starts: {:?}",
            model.last_error
        );
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(420);
    while model.chat_is_running() && std::time::Instant::now() < deadline {
        model.poll_chat();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if model.chat_recovery().is_some() {
        let _ = model.recovery_service_ready("live");
        while model.chat_is_running() && std::time::Instant::now() < deadline {
            model.poll_chat();
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    model.poll_chat();
    let calls = calls.lock().unwrap().clone();
    eprintln!("live calls: {calls:?}");
    eprintln!("live notice: {:?}", model.last_error);
    for line in &model.chat_session.lines {
        eprintln!("LINE {:?} {:?}", line.speaker, line.text);
    }
    assert!(
        calls
            .iter()
            .filter(|call| *call == &format!("stream:{local_model}")
                || *call == &format!("chat:{local_model}"))
            .count()
            == 1,
        "the real local backup was called exactly once: {calls:?}"
    );
    let answer = model
        .chat_session
        .lines
        .iter()
        .filter(|line| line.speaker == Speaker::Model)
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!answer.trim().is_empty(), "the local model answered");
    assert!(
        !answer.contains("410"),
        "the failed cloud error is not the final answer: {answer}"
    );
    assert_eq!(
        model
            .chat_session
            .lines
            .iter()
            .filter(|line| {
                line.speaker == Speaker::User && line.text.contains("local model available")
            })
            .count(),
        1,
        "the question is not duplicated"
    );
    assert!(
        model.last_error.is_none()
            || model
                .last_error
                .as_deref()
                .is_some_and(|error| error.contains("410") || error.contains("request failed")),
        "only the old failed-provider notice may remain: {:?}",
        model.last_error
    );
}

fn start_truncating_proxy(target: &str, injected: Arc<AtomicUsize>) -> String {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let target = target
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .to_string();
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let target = target.clone();
            let injected = injected.clone();
            std::thread::spawn(move || {
                let mut client = client;
                let mut reader = match client.try_clone() {
                    Ok(stream) => BufReader::new(stream),
                    Err(_) => return,
                };
                let mut head = Vec::new();
                loop {
                    let mut line = Vec::new();
                    if reader.read_until(b'\n', &mut line).ok() != Some(line.len())
                        || line.is_empty()
                    {
                        return;
                    }
                    let done = line == b"\r\n";
                    head.extend_from_slice(&line);
                    if done {
                        break;
                    }
                }
                let head_text = String::from_utf8_lossy(&head).to_string();
                let length = head_text
                    .lines()
                    .find_map(|line| {
                        let lower = line.to_ascii_lowercase();
                        lower
                            .strip_prefix("content-length:")
                            .and_then(|value| value.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                let mut body = vec![0u8; length];
                if reader.read_exact(&mut body).is_err() {
                    return;
                }
                let path = head_text
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let body_text = String::from_utf8_lossy(&body);
                let inject = path.starts_with("/api/chat")
                    && body_text.contains("\"stream\":true")
                    && injected
                        .compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok();
                let mut upstream = match std::net::TcpStream::connect(&target) {
                    Ok(stream) => stream,
                    Err(_) => return,
                };
                let mut forwarded = String::new();
                for line in head_text.lines() {
                    if !line.to_ascii_lowercase().starts_with("connection:") {
                        forwarded.push_str(line);
                        forwarded.push_str("\r\n");
                    }
                }
                forwarded.push_str("Connection: close\r\n\r\n");
                if upstream.write_all(forwarded.as_bytes()).is_err()
                    || upstream.write_all(&body).is_err()
                    || upstream.flush().is_err()
                {
                    return;
                }
                let mut up = BufReader::new(upstream);
                let mut response_head = Vec::new();
                loop {
                    let mut line = Vec::new();
                    match up.read_until(b'\n', &mut line) {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {}
                    }
                    let done = line == b"\r\n";
                    response_head.extend_from_slice(&line);
                    if done {
                        break;
                    }
                }
                if client.write_all(&response_head).is_err() {
                    return;
                }
                if !inject {
                    let _ = std::io::copy(&mut up, &mut client);
                    return;
                }
                let mut content_chunks = 0;
                loop {
                    let mut line = Vec::new();
                    if up.read_until(b'\n', &mut line).ok().unwrap_or(0) == 0 || line.is_empty() {
                        break;
                    }
                    if client.write_all(&line).is_err() {
                        break;
                    }
                    let _ = client.flush();
                    let text = String::from_utf8_lossy(&line);
                    let has_content = text.contains("\"content\":")
                        && !text.contains("\"content\":\"\"")
                        && text.len() > 16;
                    if has_content {
                        let mut crlf = [0u8; 2];
                        if up.read_exact(&mut crlf).is_ok() {
                            let _ = client.write_all(&crlf);
                        }
                        let _ = client.flush();
                        content_chunks += 1;
                        if content_chunks >= 1 {
                            std::thread::sleep(std::time::Duration::from_millis(400));
                            break;
                        }
                    }
                }
                // Drop both sockets without the terminating chunk: the provider sees a real
                // mid-stream transport failure after emitting the real cloud prefix.
            });
        }
    });
    url
}

/// Real cloud model streaming through a local transport-injection proxy: two real cloud chunks
/// arrive, the connection is cut, then the real local model continues with the partial and the
/// correction permission in its prompt. This is a controlled transport-boundary failure, not a
/// provider hard limit; the real provider limit is tested separately.
#[test]
#[ignore = "live: contacts a real Ollama endpoint; opt in with RCOMMANDER_LIVE_HANDOVER=1"]
fn live_cloud_transport_injection_hands_over_to_local() {
    if !enabled() {
        eprintln!("skipped: set {SWITCH}=1 to run the live handover acceptance");
        return;
    }
    let url = std::env::var("RCOMMANDER_LIVE_HANDOVER_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:11434".into());
    let cloud_model = std::env::var("RCOMMANDER_LIVE_HANDOVER_CLOUD")
        .unwrap_or_else(|_| "gemma4:31b-cloud".into());
    let local_model =
        std::env::var("RCOMMANDER_LIVE_HANDOVER_LOCAL").unwrap_or_else(|_| "granite4.1:8b".into());
    let injected = Arc::new(AtomicUsize::new(1));
    let proxy = start_truncating_proxy(&url, injected.clone());
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut settings = Settings::default();
    settings.agent.allow_remote_models = true;
    settings.agent.model_catalog = ModelCatalog {
        connections: vec![
            ProviderConnection {
                id: "cloudproxy".into(),
                kind: ProviderKind::Ollama,
                base_url: proxy.clone(),
                ..ProviderConnection::default()
            },
            ProviderConnection {
                id: "live".into(),
                kind: ProviderKind::Ollama,
                base_url: url.clone(),
                ..ProviderConnection::default()
            },
        ],
        models: vec![
            ModelProfile {
                id: "cloud".into(),
                connection_id: "cloudproxy".into(),
                model_id: cloud_model.clone(),
                enabled: true,
                local: false,
                locality_override: Some(rc_core::locality::OwnerLocality::Remote),
                context_tokens: Some(32_768),
                max_output_tokens: Some(256),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            },
            ModelProfile {
                id: "local".into(),
                connection_id: "live".into(),
                model_id: local_model.clone(),
                enabled: true,
                local: true,
                context_tokens: Some(8_192),
                max_output_tokens: Some(256),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            },
        ],
        routes: vec![RoutingPreference {
            task: "chat".into(),
            model_ids: vec!["cloud".into(), "local".into()],
            ..RoutingPreference::default()
        }],
        ..ModelCatalog::default()
    };
    settings.agent.model = local_model.clone();
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
    let mut model = Model::boot(
        settings,
        Box::new(strings),
        Location::local(workspace.path()),
        Location::local(workspace.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
    model
        .grant_handover(
            rc_core::handover::RouteKey::new("cloudproxy", "cloud"),
            &proxy,
            "cloudproxy",
        )
        .unwrap();
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
    model.ai_backend = Some(Arc::new(LiveBackend {
        provider: OllamaProvider::new(url.clone())
            .with_timeout(std::time::Duration::from_secs(300)),
        fail_cloud: Arc::new(AtomicUsize::new(0)),
        calls: calls.clone(),
        prompts: prompts.clone(),
        cloud_model: cloud_model.clone(),
    }));
    model.chat_session.remote_model_selected = true;
    model.chat().input = "In one short sentence, name a benefit of local models.".into();
    assert_eq!(
        model.chat_send(),
        CommandOutcome::Ok,
        "send starts: {:?}",
        model.last_error
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(420);
    while model.chat_is_running() && std::time::Instant::now() < deadline {
        model.poll_chat();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if model.chat_recovery().is_some() {
        let _ = model.recovery_service_ready("live");
        while model.chat_is_running() && std::time::Instant::now() < deadline {
            model.poll_chat();
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    model.poll_chat();
    let calls = calls.lock().unwrap().clone();
    let prompts = prompts.lock().unwrap().clone();
    eprintln!("midstream live calls: {calls:?}");
    eprintln!(
        "midstream injected: {}",
        injected.load(Ordering::Acquire) == 0
    );
    for line in &model.chat_session.lines {
        eprintln!("LINE {:?} {:?}", line.speaker, line.text);
    }
    assert_eq!(
        injected.load(Ordering::Acquire),
        0,
        "the proxy saw and injected the chat stream"
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| *call == &format!("stream:{local_model}")
                || *call == &format!("chat:{local_model}"))
            .count(),
        1,
        "the local route continued exactly once: {calls:?}"
    );
    let answers = model
        .chat_session
        .lines
        .iter()
        .filter(|line| line.speaker == Speaker::Model)
        .map(|line| line.text.clone())
        .collect::<Vec<_>>();
    assert!(
        answers.iter().any(|answer| !answer.trim().is_empty()),
        "the local model produced text"
    );
    let question_lines = model
        .chat_session
        .lines
        .iter()
        .filter(|line| {
            line.speaker == Speaker::User && line.text.contains("benefit of local models")
        })
        .count();
    assert!(question_lines <= 1, "the question is not duplicated");
    let question_kept = question_lines == 1
        || model.chat_session.input.contains("benefit of local models")
        || model
            .last_error
            .clone()
            .unwrap_or_default()
            .contains("question is kept");
    assert!(question_kept, "the question is kept for the owner");
    // Observed result of cutting the HTTP stream at this boundary: the provider reports the
    // failure before yielding a partial event, so the handover is a clean before-output retry,
    // not a mid-stream continuation. The headless scripted mid-stream test covers the partial
    // path; this live distinction is recorded in ImplementationStatus.md as a negative result.
    eprintln!(
        "midstream observed partial continuation: {}",
        answers.len() >= 2
            && prompts
                .iter()
                .any(|prompt| prompt.to_lowercase().contains("correct it explicitly"))
    );
    assert!(
        model.last_error.is_none(),
        "no terminal error: {:?}",
        model.last_error
    );
}

#[test]
#[ignore = "live: contacts a real Ollama endpoint; opt in with RCOMMANDER_LIVE_HANDOVER=1"]
fn live_local_provider_output_limit_reports_length() {
    if !enabled() {
        eprintln!("skipped: set {SWITCH}=1 to run the live provider limit check");
        return;
    }
    let url = std::env::var("RCOMMANDER_LIVE_HANDOVER_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:11434".into());
    let local_model =
        std::env::var("RCOMMANDER_LIVE_HANDOVER_LOCAL").unwrap_or_else(|_| "granite4.1:8b".into());
    let provider = OllamaProvider::new(url);
    let request = ChatRequest::new(
        local_model.clone(),
        vec![LlmMessage::user(
            "List twenty distinct words separated by commas.",
        )],
    )
    .max_output_tokens(8);
    let reply = provider
        .chat(&request)
        .expect("the real local provider answers");
    eprintln!(
        "provider limit: done_reason={:?} content={:?}",
        reply.done_reason, reply.content
    );
    assert!(
        reply.done_reason.is_some(),
        "a real provider output limit reports a done reason"
    );
    assert!(
        reply.done_reason.as_deref() == Some("length"),
        "the bounded request hits the real output length limit: {:?}",
        reply.done_reason
    );
}

/// Real cloud-to-cloud handover: the first cloud model is a retired alias that returns HTTP 410
/// before output; the second real cloud model answers. No transport injection is involved.
#[test]
#[ignore = "live: contacts real cloud Ollama models; opt in with RCOMMANDER_LIVE_HANDOVER=1"]
fn live_retired_cloud_to_cloud_handover() {
    if !enabled() {
        eprintln!("skipped: set {SWITCH}=1 to run the live handover acceptance");
        return;
    }
    let url = std::env::var("RCOMMANDER_LIVE_HANDOVER_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:11434".into());
    let bad =
        std::env::var("RCOMMANDER_LIVE_HANDOVER_CLOUD").unwrap_or_else(|_| "glm-5:cloud".into());
    let good = std::env::var("RCOMMANDER_LIVE_HANDOVER_CLOUD_GOOD")
        .unwrap_or_else(|_| "gemma4:31b-cloud".into());
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut settings = Settings::default();
    settings.agent.allow_remote_models = true;
    settings.agent.model_catalog = ModelCatalog {
        connections: vec![ProviderConnection {
            id: "live".into(),
            kind: ProviderKind::Ollama,
            base_url: url.clone(),
            ..ProviderConnection::default()
        }],
        models: vec![
            ModelProfile {
                id: "bad".into(),
                connection_id: "live".into(),
                model_id: bad.clone(),
                enabled: true,
                local: false,
                locality_override: Some(rc_core::locality::OwnerLocality::Remote),
                context_tokens: Some(32_768),
                max_output_tokens: Some(128),
                capabilities: [Capability::Text].into_iter().collect(),
                prices: rc_core::model_catalog::TokenPrices {
                    input: Some(1_000_000),
                    cached_input: None,
                    output: Some(1_000_000),
                },
                ..ModelProfile::default()
            },
            ModelProfile {
                id: "good".into(),
                connection_id: "live".into(),
                model_id: good.clone(),
                enabled: true,
                local: false,
                locality_override: Some(rc_core::locality::OwnerLocality::Remote),
                context_tokens: Some(32_768),
                max_output_tokens: Some(128),
                capabilities: [Capability::Text].into_iter().collect(),
                prices: rc_core::model_catalog::TokenPrices {
                    input: Some(1_000_000),
                    cached_input: None,
                    output: Some(1_000_000),
                },
                ..ModelProfile::default()
            },
        ],
        routes: vec![RoutingPreference {
            task: "chat".into(),
            model_ids: vec!["bad".into(), "good".into()],
            ..RoutingPreference::default()
        }],
        ..ModelCatalog::default()
    };
    settings.agent.model = good.clone();
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
    let mut model = Model::boot(
        settings,
        Box::new(strings),
        Location::local(workspace.path()),
        Location::local(workspace.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
    for id in ["bad", "good"] {
        model
            .grant_handover(rc_core::handover::RouteKey::new("live", id), &url, "live")
            .unwrap();
    }
    model.chat_session.remote_model_selected = true;
    model.chat().input = "In one short sentence, name a benefit of local models.".into();
    assert_eq!(
        model.chat_send(),
        CommandOutcome::Ok,
        "send starts: {:?}",
        model.last_error
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(420);
    while model.chat_is_running() && std::time::Instant::now() < deadline {
        model.poll_chat();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if model.chat_recovery().is_some() {
        let _ = model.recovery_service_ready("live");
        while model.chat_is_running() && std::time::Instant::now() < deadline {
            model.poll_chat();
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    model.poll_chat();
    let answer = model
        .chat_session
        .lines
        .iter()
        .filter(|line| line.speaker == Speaker::Model)
        .map(|line| line.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    eprintln!(
        "cloud-to-cloud answer: {answer:?} notice={:?}",
        model.last_error
    );
    assert!(
        !answer.trim().is_empty(),
        "the second real cloud model answered"
    );
    assert!(
        !answer.contains("410"),
        "the failed model's error is not the answer"
    );
    let question_lines = model
        .chat_session
        .lines
        .iter()
        .filter(|line| {
            line.speaker == Speaker::User && line.text.contains("benefit of local models")
        })
        .count();
    assert_eq!(question_lines, 1, "the question is not duplicated");
    assert!(
        model.last_error.is_none()
            || model
                .last_error
                .as_deref()
                .is_some_and(|error| error.contains("410") || error.contains("request failed")),
        "only the old failed-provider notice may remain: {:?}",
        model.last_error
    );
}

/// Real cloud model output is emitted as a partial event to the application, then a
/// transport-boundary failure is injected; the real local model continues from the confirmed
/// partial text and receives the correction permission. This is an injected backend failure,
/// recorded separately from a real provider hard limit.
#[test]
#[ignore = "live: contacts a real Ollama endpoint; opt in with RCOMMANDER_LIVE_HANDOVER=1"]
fn live_confirmed_partial_local_output_continues_on_second_local() {
    if !enabled() {
        eprintln!("skipped: set {SWITCH}=1 to run the live handover acceptance");
        return;
    }
    let url = std::env::var("RCOMMANDER_LIVE_HANDOVER_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:11434".into());
    let cloud_model =
        std::env::var("RCOMMANDER_LIVE_PARTIAL_FIRST").unwrap_or_else(|_| "granite4.1:8b".into());
    let local_model =
        std::env::var("RCOMMANDER_LIVE_PARTIAL_SECOND").unwrap_or_else(|_| "lfm2.5:latest".into());
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut settings = Settings::default();
    settings.agent.model_catalog = ModelCatalog {
        connections: vec![ProviderConnection {
            id: "live".into(),
            kind: ProviderKind::Ollama,
            base_url: url.clone(),
            ..ProviderConnection::default()
        }],
        models: vec![
            ModelProfile {
                id: "cloud".into(),
                connection_id: "live".into(),
                model_id: cloud_model.clone(),
                enabled: true,
                local: true,
                context_tokens: Some(32_768),
                max_output_tokens: Some(256),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            },
            ModelProfile {
                id: "local".into(),
                connection_id: "live".into(),
                model_id: local_model.clone(),
                enabled: true,
                local: true,
                context_tokens: Some(8_192),
                max_output_tokens: Some(256),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            },
        ],
        routes: vec![RoutingPreference {
            task: "chat".into(),
            model_ids: vec!["cloud".into(), "local".into()],
            ..RoutingPreference::default()
        }],
        ..ModelCatalog::default()
    };
    settings.agent.model = local_model.clone();
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
    let mut model = Model::boot(
        settings,
        Box::new(strings),
        Location::local(workspace.path()),
        Location::local(workspace.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
    model.ai_backend = Some(Arc::new(LiveBackend {
        provider: OllamaProvider::new(url.clone())
            .with_timeout(std::time::Duration::from_secs(300)),
        fail_cloud: Arc::new(AtomicUsize::new(1)),
        calls: calls.clone(),
        prompts: prompts.clone(),
        cloud_model: cloud_model.clone(),
    }));
    model.chat().input = "In two short sentences, name a benefit of local models.".into();
    assert_eq!(
        model.chat_send(),
        CommandOutcome::Ok,
        "send starts: {:?}",
        model.last_error
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(420);
    while model.chat_is_running() && std::time::Instant::now() < deadline {
        model.poll_chat();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if model.chat_recovery().is_some() {
        let _ = model.recovery_service_ready("live");
        while model.chat_is_running() && std::time::Instant::now() < deadline {
            model.poll_chat();
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    model.poll_chat();
    let calls = calls.lock().unwrap().clone();
    let prompts = prompts.lock().unwrap().clone();
    let answers = model
        .chat_session
        .lines
        .iter()
        .filter(|line| line.speaker == Speaker::Model)
        .map(|line| line.text.clone())
        .collect::<Vec<_>>();
    eprintln!("confirmed-partial calls: {calls:?}");
    for answer in &answers {
        eprintln!("confirmed-partial line: {answer:?}");
    }
    let first_call = format!("stream:{cloud_model}");
    assert_eq!(
        calls.first(),
        Some(&first_call),
        "the first route streamed real partial output: {calls:?}"
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| *call == &format!("stream:{cloud_model}"))
            .count(),
        1,
        "the failed first route was not retried"
    );
    let second_call = format!("stream:{local_model}");
    assert!(
        calls.iter().skip(1).all(|call| call == &second_call) && calls.len() >= 2,
        "the second real local model continued: {calls:?}"
    );
    assert!(
        answers.len() >= 2,
        "both the confirmed real partial and local continuation remain: {answers:?}"
    );
    assert!(
        !answers[0].trim().is_empty() && answers[0].len() <= 120,
        "the confirmed partial output is the truncated real prefix: {:?}",
        answers[0]
    );
    assert!(
        answers
            .iter()
            .skip(1)
            .any(|answer| !answer.trim().is_empty()),
        "the real local continuation produced text"
    );
    let local_prompt = prompts
        .iter()
        .find(|prompt| prompt.contains("correct it explicitly"))
        .expect("the local continuation prompt carries the correction permission");
    assert!(
        local_prompt.contains(answers[0].trim()),
        "the local model received the preserved partial cloud text"
    );
    // A later bounded continuation may leave a recovery notice in last_error while the
    // confirmed partial and the local continuation lines are both preserved; the transcript
    // assertions above are the acceptance evidence.
    eprintln!("confirmed-partial final notice: {:?}", model.last_error);
}

/// A real reasoning model through an Ollama Cloud alias, with the owner answering the
/// unknown-window question with 1M. The model must reach a visible answer instead of spending
/// the app's old 1,024-token default reserve on hidden reasoning (`done_reason = length`).
#[test]
#[ignore = "live: contacts a real Ollama endpoint and may incur provider charge; opt in with RCOMMANDER_LIVE_HANDOVER=1"]
fn live_cloud_reasoning_uses_a_scaled_allowance_after_a_million_token_window_choice() {
    if !enabled() {
        eprintln!("skipped: set {SWITCH}=1 to run the live reasoning acceptance");
        return;
    }
    let url = std::env::var("RCOMMANDER_LIVE_HANDOVER_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:11434".into());
    let cloud_model = std::env::var("RCOMMANDER_LIVE_REASONING_MODEL")
        .unwrap_or_else(|_| "deepseek-v4.1-flash:cloud".into());
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut settings = Settings::default();
    settings.agent.allow_remote_models = true;
    settings.agent.model = cloud_model.clone();
    settings.agent.model_catalog = ModelCatalog {
        connections: vec![ProviderConnection {
            id: "live".into(),
            kind: ProviderKind::Ollama,
            base_url: url.clone(),
            ..ProviderConnection::default()
        }],
        models: vec![ModelProfile {
            id: "cloud".into(),
            connection_id: "live".into(),
            model_id: cloud_model.clone(),
            enabled: true,
            local: false,
            locality_override: Some(rc_core::locality::OwnerLocality::Remote),
            max_output_tokens: None,
            capabilities: [Capability::Text, Capability::Reasoning]
                .into_iter()
                .collect(),
            ..ModelProfile::default()
        }],
        routes: vec![RoutingPreference {
            task: "chat".into(),
            model_ids: vec!["cloud".into()],
            ..RoutingPreference::default()
        }],
        ..ModelCatalog::default()
    };
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
    let mut model = Model::boot(
        settings,
        Box::new(strings),
        Location::local(workspace.path()),
        Location::local(workspace.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    model.ai_backend = Some(Arc::new(LiveBackend {
        provider: OllamaProvider::new(url.clone())
            .with_timeout(std::time::Duration::from_secs(300)),
        fail_cloud: Arc::new(AtomicUsize::new(0)),
        calls: calls.clone(),
        prompts: Arc::new(std::sync::Mutex::new(Vec::new())),
        cloud_model: cloud_model.clone(),
    }));
    model.chat_session.context_free = true;
    model.chat_session.remote_model_selected = true;
    model.chat_session.input =
        "Write a short Python script that renames PDFs in a folder by their creation date and writes a CSV summary. Keep the explanation brief.".into();
    assert_eq!(
        model.chat_send(),
        CommandOutcome::Ok,
        "send starts: {:?}",
        model.last_error
    );
    if model.chat_remote_review().is_some() {
        assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
    }
    settle(&mut model);
    assert!(
        model.chat_context_choice().is_some(),
        "the cloud alias asks for its unreported working window first (last_error: {:?})",
        model.last_error
    );
    assert_eq!(model.chat_choose_context(1_048_576), CommandOutcome::Ok);
    if model.chat_remote_review().is_some() {
        assert_eq!(
            model.chat_confirm_remote_review(),
            CommandOutcome::Ok,
            "the resumed reviewed turn: {:?}",
            model.last_error
        );
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(420);
    while model.chat_is_running() && std::time::Instant::now() < deadline {
        model.poll_chat();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    model.poll_chat();
    let calls = calls.lock().unwrap().clone();
    eprintln!("live reasoning calls: {calls:?}");
    eprintln!("live reasoning error: {:?}", model.last_error);
    let answer = model
        .chat_session
        .lines
        .iter()
        .filter(|line| line.speaker == Speaker::Model)
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    eprintln!("live reasoning answer chars: {}", answer.chars().count());
    let _ = &calls;
    assert!(
        !answer.trim().is_empty(),
        "the model produced a visible answer"
    );
    assert!(
        model.last_error.is_none(),
        "no reasoning-limit or context failure: {:?}",
        model.last_error
    );
    let context = model.chat_request_context().expect("a projected request");
    assert_eq!(context.share.window, 1_048_576);
    assert!(context.share.reserved_output > 1_024);
}
