//! Milestone 2A acceptance: verified capabilities, identity separation, evidence persistence and
//! honesty for the generic OpenAI-compatible provider. Deterministic loopback fixture only; no
//! real provider is contacted and every profile is an isolated temporary directory.

use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::model_catalog::ModelProfile;
use rc_core::provider_evidence::{
    CapabilityEvidence, EvidenceEnvironment, EvidenceSource, EvidenceStatus, ProviderEvidenceStore,
};
use rc_core::provider_operations::{Availability, Provenance, ProviderOperation};
use rc_core::provider_plugin::PROVIDER_PLUGIN_MANIFEST;
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_runtime::provider_inspection::{
    AdapterImplementation, DefinitionState, ExtensionState, SuggestedAction, VerificationStatus,
};
use rc_runtime::provider_verification::VerificationScope;
use rc_runtime::verification_admission::{VerificationAdmissionBlock, VerificationRoute};
use rcommander::i18n::TranslatorStrings;
use rcommander::model::provider_discovery_job::ProviderDiscoveryState;
use rcommander::model::provider_verification_job::ProviderVerificationState;
use rcommander::model::{CommandOutcome, Model};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{JoinHandle, sleep};
use std::time::{Duration, Instant};

const MODEL: &str = "small";
const SECRET_ONE: &str = "fixture-secret-one-DO-NOT-STORE";
const SECRET_TWO: &str = "fixture-secret-two-DO-NOT-STORE";
const SECRET_MODEL: &str = "fixture-secret-three-DO-NOT-STORE";

#[derive(Clone)]
struct TestGate {
    state: Arc<(Mutex<bool>, Condvar)>,
}

impl std::fmt::Debug for TestGate {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("TestGate")
    }
}

impl TestGate {
    fn new() -> Self {
        Self {
            state: Arc::new((Mutex::new(false), Condvar::new())),
        }
    }

    fn wait(&self, timeout: Duration) -> bool {
        let (lock, signal) = &*self.state;
        let guard = lock.lock().unwrap();
        if *guard {
            return true;
        }
        let (guard, _) = signal
            .wait_timeout_while(guard, timeout, |released| !*released)
            .unwrap();
        *guard
    }

    fn release(&self) {
        let (lock, signal) = &*self.state;
        *lock.lock().unwrap() = true;
        signal.notify_all();
    }
}

#[derive(Clone, Debug)]
struct FixtureMode {
    models_404: bool,
    reject_stream_options: bool,
    usage: bool,
    usage_without_option: bool,
    auth_key: Option<String>,
    stream_reply: String,
    plain_reply: String,
    delay_ms: u64,
    gate: Option<TestGate>,
    accept_cloud_model: bool,
}

impl FixtureMode {
    fn stream_with_usage() -> Self {
        Self {
            models_404: false,
            reject_stream_options: false,
            usage: true,
            usage_without_option: true,
            auth_key: None,
            stream_reply: "FIXTURE-STREAM-OK\nline two".into(),
            plain_reply: "FIXTURE-PLAIN-OK".into(),
            delay_ms: 0,
            gate: None,
            accept_cloud_model: false,
        }
    }

    fn plain_without_usage() -> Self {
        Self {
            models_404: false,
            reject_stream_options: false,
            usage: false,
            usage_without_option: false,
            auth_key: None,
            stream_reply: "FIXTURE-STREAM-NO-USAGE".into(),
            plain_reply: "FIXTURE-PLAIN-NO-USAGE".into(),
            delay_ms: 0,
            gate: None,
            accept_cloud_model: false,
        }
    }

    fn manual_models_404() -> Self {
        Self {
            models_404: true,
            usage: true,
            usage_without_option: true,
            ..Self::stream_with_usage()
        }
    }

    fn rejects_stream_options() -> Self {
        Self {
            reject_stream_options: true,
            usage: false,
            usage_without_option: false,
            ..Self::stream_with_usage()
        }
    }
}

#[derive(Clone, Debug)]
struct RecordedRequest {
    path: String,
    body: Option<String>,
}

struct FixtureState {
    mode: Mutex<FixtureMode>,
    requests: Mutex<Vec<RecordedRequest>>,
}

impl FixtureState {
    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }
    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

struct FixtureServer {
    port: u16,
    base_url: String,
    state: Arc<FixtureState>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl FixtureServer {
    fn start(mode: FixtureMode) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture");
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(FixtureState {
            mode: Mutex::new(mode),
            requests: Mutex::new(Vec::new()),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_server(listener, state.clone(), stop.clone());
        Self {
            port,
            base_url: format!("http://127.0.0.1:{port}/v1"),
            state,
            stop,
            handle: Some(handle),
        }
    }

    fn set_mode(&self, mode: FixtureMode) {
        *self.state.mode.lock().unwrap() = mode;
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }

    /// Restart on the same port, proving an endpoint that was temporarily unreachable returns.
    fn restart(&mut self, mode: FixtureMode) -> bool {
        self.stop();
        *self.state.mode.lock().unwrap() = mode;
        for _ in 0..20 {
            match TcpListener::bind(("127.0.0.1", self.port)) {
                Ok(listener) => {
                    let stop = Arc::new(AtomicBool::new(false));
                    let handle = spawn_server(listener, self.state.clone(), stop.clone());
                    self.stop = stop;
                    self.handle = Some(handle);
                    return true;
                }
                Err(_) => sleep(Duration::from_millis(50)),
            }
        }
        false
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn spawn_server(
    listener: TcpListener,
    state: Arc<FixtureState>,
    stop: Arc<AtomicBool>,
) -> JoinHandle<()> {
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let state = state.clone();
                    std::thread::spawn(move || {
                        let _ = handle_connection(stream, state);
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    })
}

fn handle_connection(mut stream: TcpStream, state: Arc<FixtureState>) -> std::io::Result<()> {
    // Accepted sockets on Windows inherit the listener's non-blocking mode; restore blocking
    // reads so the request line/headers are never dropped as WouldBlock.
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
    let mut headers = Vec::new();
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
    let mut body = vec![0u8; length];
    if length > 0 {
        reader.read_exact(&mut body)?;
    }
    let body = String::from_utf8_lossy(&body).to_string();
    state.requests.lock().unwrap().push(RecordedRequest {
        path: path.clone(),
        body: (!body.is_empty()).then(|| body.clone()),
    });
    let mode = state.mode.lock().unwrap().clone();
    if let Some(gate) = &mode.gate {
        gate.wait(Duration::from_secs(10));
    }
    if mode.delay_ms > 0 {
        sleep(Duration::from_millis(mode.delay_ms));
    }
    if let Some(expected) = &mode.auth_key {
        let authorized = headers
            .iter()
            .find(|(name, _)| name == "authorization")
            .is_some_and(|(_, value)| value == &format!("Bearer {expected}"));
        if !authorized {
            return write_json(
                &mut stream,
                401,
                &json!({"error": {"message": "invalid api key"}}),
            );
        }
    }
    if method == "GET" && path == "/v1/models" {
        if mode.models_404 {
            return write_json(
                &mut stream,
                404,
                &json!({"error": {"message": "listing disabled"}}),
            );
        }
        return write_json(
            &mut stream,
            200,
            &json!({"object": "list", "data": if mode.accept_cloud_model {
                vec![
                    json!({"id": MODEL, "object": "model", "context_length": 8192}),
                    json!({"id": "small-cloud", "object": "model", "context_length": 8192}),
                ]
            } else {
                vec![
                    json!({"id": MODEL, "object": "model", "context_length": 8192}),
                    json!({"id": "other", "object": "model"}),
                ]
            }}),
        );
    }
    if method == "POST" && path == "/v1/chat/completions" {
        let parsed: Value = match serde_json::from_str(&body) {
            Ok(value) => value,
            Err(_) => {
                return write_json(
                    &mut stream,
                    400,
                    &json!({"error": {"message": "body is not JSON"}}),
                );
            }
        };
        let model = parsed["model"].as_str().unwrap_or("");
        let streaming = parsed["stream"].as_bool().unwrap_or(false);
        let include_usage = parsed["stream_options"]["include_usage"]
            .as_bool()
            .unwrap_or(false);
        if mode.reject_stream_options && streaming && include_usage {
            return write_json(
                &mut stream,
                400,
                &json!({"error": {"message": "unknown request field: stream_options"}}),
            );
        }
        if model != MODEL && !(mode.accept_cloud_model && model == "small-cloud") {
            return write_json(
                &mut stream,
                404,
                &json!({"error": {"message": "model not found"}}),
            );
        }
        if !streaming {
            let mut response = json!({
                "id": "chatcmpl-fixture",
                "object": "chat.completion",
                "model": MODEL,
                "choices": [{"index": 0, "message": {"role": "assistant", "content": mode.plain_reply}, "finish_reason": "stop"}]
            });
            if mode.usage {
                response["usage"] =
                    json!({"prompt_tokens": 11, "completion_tokens": 5, "total_tokens": 16});
            }
            return write_json(&mut stream, 200, &response);
        }
        let mut sse = String::new();
        let push = |sse: &mut String, value: Value| {
            sse.push_str("data: ");
            sse.push_str(&value.to_string());
            sse.push_str("\n\n");
        };
        push(
            &mut sse,
            json!({"id":"chatcmpl-fixture","object":"chat.completion.chunk","model":MODEL,"choices":[{"index":0,"delta":{"role":"assistant","content":""}}]}),
        );
        for piece in mode.stream_reply.split_inclusive('\n') {
            push(
                &mut sse,
                json!({"id":"chatcmpl-fixture","object":"chat.completion.chunk","model":MODEL,"choices":[{"index":0,"delta":{"content":piece}}]}),
            );
        }
        push(
            &mut sse,
            json!({"id":"chatcmpl-fixture","object":"chat.completion.chunk","model":MODEL,"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
        );
        let include = mode.usage && (include_usage || mode.usage_without_option);
        if include {
            push(
                &mut sse,
                json!({"id":"chatcmpl-fixture","object":"chat.completion.chunk","model":MODEL,"choices":[],"usage":{"prompt_tokens":11,"completion_tokens":5,"total_tokens":16}}),
            );
        }
        sse.push_str("data: [DONE]\n\n");
        return write_body(&mut stream, 200, "text/event-stream", &sse);
    }
    write_json(
        &mut stream,
        404,
        &json!({"error": {"message": "not found"}}),
    )
}

fn write_json(stream: &mut TcpStream, status: u16, value: &Value) -> std::io::Result<()> {
    write_body(stream, status, "application/json", &value.to_string())
}

fn write_body(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} Status\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}

fn install_definition(
    profile: &Path,
    id: &str,
    base_url: &str,
    requires_auth: bool,
    dynamic_models: bool,
) {
    let directory = profile.join("providers");
    std::fs::create_dir_all(&directory).unwrap();
    let value = json!({
        "name": id,
        "engine": "openai",
        "display_name": id,
        "description": "Fixture provider definition",
        "base_url": base_url,
        "requires_auth": requires_auth,
        "supports_streaming": true,
        "dynamic_models": dynamic_models,
        "timeout_seconds": 5,
        "models": if dynamic_models { json!([]) } else { json!([{"name": MODEL, "context_limit": 4096}]) }
    });
    std::fs::write(
        directory.join(format!("{id}.json")),
        serde_json::to_string_pretty(&value).unwrap(),
    )
    .unwrap();
}

fn install_plugin(profile: &Path, folder: &str, plugin_id: &str, definition_id: &str) {
    let directory = profile.join("plugins").join("providers").join(folder);
    std::fs::create_dir_all(&directory).unwrap();
    let manifest = format!(
        r#"
schema_version = 1

[plugin]
id = "{plugin_id}"
name = "Fixture management extension"
version = "1.0.0"
kind = "declarative"

[compatibility]
api_version = 1

[defines]
id = "{definition_id}"
display_name = "{definition_id}"
protocol = "openai_chat"
base_url = "http://127.0.0.1:1234/v1"
requires_auth = false

[contribution]
priority = 10

[[contribution.operations]]
operation = "set_context_size"
note = "fixture context tuner"
"#
    );
    std::fs::write(directory.join(PROVIDER_PLUGIN_MANIFEST), manifest).unwrap();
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

fn add_definition_live(
    model: &mut Model,
    definition: &rc_core::provider_definition::ProviderDefinition,
) -> ProviderConnection {
    let mut catalogue = std::mem::take(&mut model.settings.agent.model_catalog);
    let created = model
        .add_definition_connection(&mut catalogue, definition)
        .expect("connection from definition");
    model.settings.agent.model_catalog = catalogue;
    created
}

fn add_manual_live(model: &mut Model, connection_id: &str, model_id: &str) -> String {
    let mut catalogue = std::mem::take(&mut model.settings.agent.model_catalog);
    let created = model
        .add_manual_model_to(&mut catalogue, connection_id, model_id, true)
        .expect("manual model");
    model.settings.agent.model_catalog = catalogue;
    created
}

fn edit_live(model: &mut Model, edit: impl FnOnce(&mut rc_core::model_catalog::ModelCatalog)) {
    let mut catalogue = std::mem::take(&mut model.settings.agent.model_catalog);
    edit(&mut catalogue);
    model.settings.agent.model_catalog = catalogue;
}

fn find_connection(model: &Model, id: &str) -> ProviderConnection {
    model
        .settings
        .agent
        .model_catalog
        .connections
        .iter()
        .find(|connection| connection.id == id)
        .cloned()
        .unwrap()
}

fn profile_for(model: &Model, connection_id: &str) -> String {
    model
        .settings
        .agent
        .model_catalog
        .models
        .iter()
        .find(|profile| profile.connection_id == connection_id && profile.model_id == MODEL)
        .unwrap_or_else(|| panic!("no model {MODEL} for {connection_id}"))
        .id
        .clone()
}

fn op(
    report: &rc_runtime::provider_inspection::ConnectionInspection,
    operation: ProviderOperation,
) -> &rc_runtime::provider_inspection::OperationInspection {
    report
        .operations
        .iter()
        .find(|row| row.operation == operation)
        .unwrap()
}

fn verify(
    model: &mut Model,
    connection_id: &str,
    model_id: Option<&str>,
    streaming: bool,
) -> rc_runtime::provider_verification::VerificationReport {
    let scope = if model_id.is_some() {
        VerificationScope::bounded_generation(streaming)
    } else {
        VerificationScope::metadata_only()
    }
    .with_environment(EvidenceEnvironment::Fixture);
    model
        .verify_provider_capabilities(connection_id, model_id, scope, true)
        .expect("verification report")
}

#[test]
fn two_connections_same_definition_have_independent_evidence_and_definition_scoped_extensions() {
    let first_server = FixtureServer::start(FixtureMode::stream_with_usage());
    let second_server = FixtureServer::start(FixtureMode::plain_without_usage());
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let profile_path = profile.path();
    install_definition(
        profile_path,
        "lm-studio",
        &first_server.base_url,
        true,
        true,
    );
    install_definition(profile_path, "jan", &first_server.base_url, false, true);
    install_plugin(profile_path, "lm-context", "acme.lm-context", "lm-studio");
    let mut settings = Settings {
        language: "en".into(),
        ..Settings::default()
    };
    settings.agent.allow_remote_models = true;
    let mut model = boot(profile_path, workspace.path(), settings);
    model.unlock_secrets("fixture-passphrase").unwrap();

    let lm_definition = model
        .provider_definitions()
        .find("lm-studio")
        .unwrap()
        .definition
        .clone();
    let jan_definition = model
        .provider_definitions()
        .find("jan")
        .unwrap()
        .definition
        .clone();
    let mut first = add_definition_live(&mut model, &lm_definition);
    assert_eq!(first.definition_id.as_deref(), Some("lm-studio"));
    first.base_url = first_server.base_url.clone();
    first.display_name = Some("LM One".into());
    let mut second = add_definition_live(&mut model, &lm_definition);
    second.base_url = second_server.base_url.clone();
    second.display_name = Some("LM Two".into());
    second.supports_streaming = Some(false);
    let first_id = first.id.clone();
    let second_id = second.id.clone();
    edit_live(&mut model, |catalogue| {
        *catalogue
            .connections
            .iter_mut()
            .find(|connection| connection.id == first_id)
            .unwrap() = first.clone();
        *catalogue
            .connections
            .iter_mut()
            .find(|connection| connection.id == second_id)
            .unwrap() = second.clone();
    });
    let jan = add_definition_live(&mut model, &jan_definition);
    let jan_id = jan.id.clone();
    edit_live(&mut model, |catalogue| {
        catalogue
            .connections
            .iter_mut()
            .find(|connection| connection.id == jan_id)
            .unwrap()
            .base_url = first_server.base_url.clone();
    });

    model
        .remember_provider_key(&find_connection(&model, &first_id), SECRET_ONE)
        .unwrap();
    model
        .remember_provider_key(&find_connection(&model, &second_id), SECRET_TWO)
        .unwrap();
    first_server.set_mode(FixtureMode {
        auth_key: Some(SECRET_ONE.into()),
        ..FixtureMode::stream_with_usage()
    });
    // second_server accepts the stored key without requiring it; it answers plain text without usage.

    add_manual_live(&mut model, &first_id, MODEL);
    add_manual_live(&mut model, &second_id, MODEL);
    add_manual_live(&mut model, &jan_id, MODEL);
    let first_model = profile_for(&model, &first_id);
    let second_model = profile_for(&model, &second_id);
    let jan_model = profile_for(&model, &jan_id);

    // A. Identity & extensions: lm-studio connection receives only its own management extension;
    // jan (same protocol, different definition) and a manual connection receive none.
    let jan_report = model
        .provider_capability_inspection(&jan_id, Some(&jan_model))
        .unwrap();
    assert_eq!(jan_report.definition_id.as_deref(), Some("jan"));
    assert!(
        jan_report.extensions.is_empty(),
        "{:?}",
        jan_report.extensions
    );
    assert_eq!(
        op(&jan_report, ProviderOperation::SetContextSize)
            .resolution
            .availability,
        Availability::Unsupported
    );
    let first_report = model
        .provider_capability_inspection(&first_id, Some(&first_model))
        .unwrap();
    assert_eq!(
        first_report.definition.state,
        DefinitionState::Active { bundled: false }
    );
    assert_eq!(first_report.extensions.len(), 1);
    assert_eq!(first_report.extensions[0].state, ExtensionState::Active);
    let plugin_claim = op(&first_report, ProviderOperation::SetContextSize);
    assert!(plugin_claim.resolution.is_supported());
    assert_eq!(
        plugin_claim.resolution.provenance,
        Provenance::PluginReported
    );
    assert_eq!(
        plugin_claim.verification,
        VerificationStatus::DeclaredUnverified
    );
    assert!(
        !plugin_claim.verified,
        "a plugin claim is never host-verified"
    );

    // Ordinary discovery is evidence: ListModels and explicit context metadata become verified.
    assert_eq!(
        model.discover_models(&first_id),
        CommandOutcome::Ok,
        "{}",
        model.status
    );
    let after_discovery = model
        .provider_capability_inspection(&first_id, Some(&first_model))
        .unwrap();
    let listing = op(&after_discovery, ProviderOperation::ListModels);
    assert_eq!(listing.verification, VerificationStatus::Verified);
    assert_eq!(
        listing.evidence.as_ref().unwrap().source,
        EvidenceSource::ProviderListing
    );
    assert_eq!(
        op(&after_discovery, ProviderOperation::GetContextLimit).verification,
        VerificationStatus::Verified
    );
    // Built-in declarations are adapter-declared, never provider-reported.
    assert_eq!(
        op(&after_discovery, ProviderOperation::Generate)
            .resolution
            .provenance,
        Provenance::AdapterDeclared
    );

    // B. Two instances of the same definition have independent evidence.
    let first_verify = verify(&mut model, &first_id, Some(&first_model), true);
    assert!(first_verify.step("inference").is_some_and(|step| step.ok));
    assert!(first_verify.step("streaming").is_some_and(|step| step.ok));
    assert!(first_verify.step("usage").is_some_and(|step| step.ok));
    assert!(
        first_verify
            .step("stream_options")
            .is_some_and(|step| step.ok)
    );
    let first_after = model
        .provider_capability_inspection(&first_id, Some(&first_model))
        .unwrap();
    for operation in [
        ProviderOperation::Generate,
        ProviderOperation::Stream,
        ProviderOperation::GetUsage,
        ProviderOperation::StreamOptions,
    ] {
        let row = op(&first_after, operation);
        assert_eq!(
            row.verification,
            VerificationStatus::Verified,
            "{operation:?}"
        );
        assert!(row.verified);
        assert!(row.evidence.as_ref().is_some_and(
            |evidence| evidence.fresh && evidence.environment == EvidenceEnvironment::Fixture
        ));
    }
    let second_before = model
        .provider_capability_inspection(&second_id, Some(&second_model))
        .unwrap();
    assert_eq!(
        op(&second_before, ProviderOperation::Generate).verification,
        VerificationStatus::DeclaredUnverified,
        "first connection evidence must not become second connection evidence"
    );
    assert!(
        op(&second_before, ProviderOperation::GetUsage)
            .evidence
            .is_none()
    );

    let second_verify = verify(&mut model, &second_id, Some(&second_model), true);
    assert!(second_verify.step("inference").is_some_and(|step| step.ok));
    assert!(second_verify.step("streaming").is_some_and(|step| !step.ok));
    assert!(second_verify.step("usage").is_some_and(|step| !step.ok));
    let second_after = model
        .provider_capability_inspection(&second_id, Some(&second_model))
        .unwrap();
    assert_eq!(
        op(&second_after, ProviderOperation::Generate).verification,
        VerificationStatus::Verified
    );
    assert_eq!(
        op(&second_after, ProviderOperation::Stream).verification,
        VerificationStatus::DeclaredUnverified,
        "non-streaming connection is not verified for streaming"
    );
    assert_eq!(
        op(&second_after, ProviderOperation::GetUsage).verification,
        VerificationStatus::NotObserved,
        "a response without usage does not verify usage reporting"
    );
    assert_eq!(
        op(&second_after, ProviderOperation::GetUsage).verification,
        VerificationStatus::NotObserved
    );
    // First connection's evidence is still its own after the second verification.
    let first_again = model
        .provider_capability_inspection(&first_id, Some(&first_model))
        .unwrap();
    assert_eq!(
        op(&first_again, ProviderOperation::Stream).verification,
        VerificationStatus::Verified
    );

    // Another model on the same connection does not inherit model-specific evidence.
    let other_profile = ModelProfile {
        id: format!("{first_id}:other"),
        connection_id: first_id.clone(),
        model_id: "other".into(),
        enabled: true,
        capabilities: [rc_core::model_catalog::Capability::Text]
            .into_iter()
            .collect(),
        ..ModelProfile::default()
    };
    let other_id = other_profile.id.clone();
    edit_live(&mut model, |catalogue| catalogue.models.push(other_profile));
    let other_report = model
        .provider_capability_inspection(&first_id, Some(&other_id))
        .unwrap();
    assert_eq!(
        op(&other_report, ProviderOperation::Generate).verification,
        VerificationStatus::DeclaredUnverified
    );
    assert_eq!(
        op(&other_report, ProviderOperation::Generate).next_step,
        SuggestedAction::VerifyInference
    );
    // Unrelated model evidence never appears for a connection-wide operation or another model.

    // J. Restart restores valid evidence without storing secrets.
    let evidence_text = std::fs::read_to_string(model.provider_evidence_path()).unwrap();
    for secret in [SECRET_ONE, SECRET_TWO] {
        assert!(
            !evidence_text.contains(secret),
            "credential leaked into evidence file"
        );
    }
    let settings_path = profile_path.join("settings.toml");
    model.settings.save(&settings_path).unwrap();
    let reloaded = Settings::load(&settings_path).unwrap();
    drop(model);
    let mut reopened = boot(profile_path, workspace.path(), reloaded);
    reopened.unlock_secrets("fixture-passphrase").unwrap();
    let restored = reopened
        .provider_capability_inspection(&first_id, Some(&first_model))
        .unwrap();
    assert_eq!(
        op(&restored, ProviderOperation::Stream).verification,
        VerificationStatus::Verified
    );
    assert_eq!(
        op(&restored, ProviderOperation::GetUsage).verification,
        VerificationStatus::Verified
    );
    let restored_second = reopened
        .provider_capability_inspection(&second_id, Some(&second_model))
        .unwrap();
    assert_eq!(
        op(&restored_second, ProviderOperation::Generate).verification,
        VerificationStatus::Verified
    );
    assert_eq!(
        op(&restored_second, ProviderOperation::GetUsage).verification,
        VerificationStatus::NotObserved
    );
    let restored_jan = reopened
        .provider_capability_inspection(&jan_id, Some(&jan_model))
        .unwrap();
    assert_eq!(
        op(&restored_jan, ProviderOperation::Generate).verification,
        VerificationStatus::DeclaredUnverified
    );

    // F. Changing one connection's endpoint invalidates only that connection's evidence.
    edit_live(&mut reopened, |catalogue| {
        catalogue
            .connections
            .iter_mut()
            .find(|connection| connection.id == second_id)
            .unwrap()
            .base_url = "http://127.0.0.1:9/v1".into();
    });
    let second_changed = reopened
        .provider_capability_inspection(&second_id, Some(&second_model))
        .unwrap();
    let changed_generate = op(&second_changed, ProviderOperation::Generate);
    assert_eq!(
        changed_generate.verification,
        VerificationStatus::DeclaredUnverified
    );
    assert!(changed_generate.evidence.is_none());
    assert!(changed_generate.stale_evidence.is_some());
    assert!(
        changed_generate
            .stale_evidence
            .as_ref()
            .unwrap()
            .stale_reason
            .as_deref()
            .unwrap()
            .contains("configuration")
    );
    let first_still = reopened
        .provider_capability_inspection(&first_id, Some(&first_model))
        .unwrap();
    assert_eq!(
        op(&first_still, ProviderOperation::Stream).verification,
        VerificationStatus::Verified
    );
}

#[test]
fn manual_model_without_discovery_and_stream_options_rejection_are_evaluated_independently() {
    let plain_server = FixtureServer::start(FixtureMode::manual_models_404());
    let rejecting_server = FixtureServer::start(FixtureMode::rejects_stream_options());
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let profile_path = profile.path();
    let mut settings = Settings {
        language: "en".into(),
        ..Settings::default()
    };
    settings.agent.allow_remote_models = true;
    let mut model = boot(profile_path, workspace.path(), settings);
    model.unlock_secrets("fixture-passphrase").unwrap();

    // C. A provider that returns 404 for /v1/models still works with a manual model identifier.
    let mut manual = ProviderConnection::new("manual", &plain_server.base_url);
    manual.kind = ProviderKind::OpenAiCompatible;
    manual.base_url = plain_server.base_url.clone();
    manual.manual_models = vec![MODEL.into()];
    manual.dynamic_models = Some(true);
    let manual_id = manual.id.clone();
    let mut catalogue = std::mem::take(&mut model.settings.agent.model_catalog);
    model
        .add_connection_to(&mut catalogue, manual.clone())
        .unwrap();
    model.settings.agent.model_catalog = catalogue;
    let manual_profile = add_manual_live(&mut model, &manual_id, MODEL);
    let metadata = verify(&mut model, &manual_id, None, false);
    assert!(
        metadata
            .step("metadata_listing")
            .is_some_and(|step| step.ok)
    );
    let after_metadata = model
        .provider_capability_inspection(&manual_id, Some(&manual_profile))
        .unwrap();
    let listing = op(&after_metadata, ProviderOperation::ListModels);
    assert_eq!(
        listing.verification,
        VerificationStatus::ObservedNotSupported
    );
    assert!(matches!(
        listing.effective_availability,
        Availability::Unsupported
    ));
    assert_eq!(listing.next_step, SuggestedAction::EnterManualModel);
    assert_eq!(
        op(&after_metadata, ProviderOperation::Generate).verification,
        VerificationStatus::DeclaredUnverified
    );
    let generation = verify(&mut model, &manual_id, Some(&manual_profile), true);
    assert!(generation.step("inference").is_some_and(|step| step.ok));
    let after_generation = model
        .provider_capability_inspection(&manual_id, Some(&manual_profile))
        .unwrap();
    assert_eq!(
        op(&after_generation, ProviderOperation::Generate).verification,
        VerificationStatus::Verified
    );
    assert_eq!(
        op(&after_generation, ProviderOperation::Stream).verification,
        VerificationStatus::Verified
    );
    assert_eq!(
        op(&after_generation, ProviderOperation::ListModels).verification,
        VerificationStatus::ObservedNotSupported
    );

    // H. A server that rejects stream_options still streams without it; streaming, usage and
    // stream_options are evaluated independently.
    let mut reject = ProviderConnection::new("reject", &rejecting_server.base_url);
    reject.kind = ProviderKind::OpenAiCompatible;
    reject.base_url = rejecting_server.base_url.clone();
    reject.manual_models = vec![MODEL.into()];
    reject.dynamic_models = Some(false);
    let reject_id = reject.id.clone();
    let mut catalogue = std::mem::take(&mut model.settings.agent.model_catalog);
    model.add_connection_to(&mut catalogue, reject).unwrap();
    model.settings.agent.model_catalog = catalogue;
    let reject_profile = add_manual_live(&mut model, &reject_id, MODEL);
    let report = verify(&mut model, &reject_id, Some(&reject_profile), true);
    assert!(
        report.step("inference").is_some_and(|step| step.ok),
        "{:?}",
        report.steps
    );
    assert!(
        report.step("streaming").is_some_and(|step| step.ok),
        "{:?}",
        report.steps
    );
    assert!(
        report.step("usage").is_some_and(|step| !step.ok),
        "{:?}",
        report.steps
    );
    assert!(
        report
            .step("stream_options")
            .is_some_and(|step| !step.ok && step.detail.contains("without it")),
        "{:?}",
        report.steps
    );
    let inspected = model
        .provider_capability_inspection(&reject_id, Some(&reject_profile))
        .unwrap();
    assert_eq!(
        op(&inspected, ProviderOperation::Generate).verification,
        VerificationStatus::Verified
    );
    assert_eq!(
        op(&inspected, ProviderOperation::Stream).verification,
        VerificationStatus::Verified
    );
    assert_eq!(
        op(&inspected, ProviderOperation::GetUsage).verification,
        VerificationStatus::NotObserved,
        "missing usage must not be reported as verified usage reporting"
    );
    assert_eq!(
        op(&inspected, ProviderOperation::StreamOptions).verification,
        VerificationStatus::ObservedNotSupported
    );
    assert!(matches!(
        op(&inspected, ProviderOperation::StreamOptions).effective_availability,
        Availability::Unsupported
    ));
    let bodies: Vec<String> = rejecting_server
        .state
        .requests()
        .into_iter()
        .filter(|request| request.path == "/v1/chat/completions")
        .filter_map(|request| request.body)
        .collect();
    assert!(bodies.iter().any(|body| body.contains("stream_options")));
    assert!(bodies.iter().any(|body| !body.contains("stream_options")));
    // Static catalogue never claimed remote discovery: no ListModels evidence was fabricated.
    let static_report = model
        .provider_capability_inspection(&reject_id, Some(&reject_profile))
        .unwrap();
    assert_eq!(
        op(&static_report, ProviderOperation::ListModels).verification,
        VerificationStatus::DeclaredUnverified
    );

    // I. A disabled management plugin does not prevent ordinary inference through the adapter.
    install_plugin(
        profile_path,
        "disabled-ext",
        "acme.disabled",
        "fixture-disabled",
    );
    let mut disabled_connection =
        ProviderConnection::new("disabled-ext-conn", &plain_server.base_url);
    disabled_connection.kind = ProviderKind::OpenAiCompatible;
    disabled_connection.base_url = plain_server.base_url.clone();
    disabled_connection.definition_id = Some("fixture-disabled".into());
    disabled_connection.manual_models = vec![MODEL.into()];
    disabled_connection.dynamic_models = Some(false);
    let disabled_id = disabled_connection.id.clone();
    let mut catalogue = std::mem::take(&mut model.settings.agent.model_catalog);
    model
        .add_connection_to(&mut catalogue, disabled_connection)
        .unwrap();
    model.settings.agent.model_catalog = catalogue;
    model.settings.plugins.set_enabled("acme.disabled", false);
    let disabled_profile = add_manual_live(&mut model, &disabled_id, MODEL);
    let report = verify(&mut model, &disabled_id, Some(&disabled_profile), false);
    assert!(
        report.step("inference").is_some_and(|step| step.ok),
        "{:?}",
        report.steps
    );
    let inspected = model
        .provider_capability_inspection(&disabled_id, Some(&disabled_profile))
        .unwrap();
    assert_eq!(
        op(&inspected, ProviderOperation::Generate).verification,
        VerificationStatus::Verified
    );
    assert_eq!(inspected.extensions.len(), 1);
    assert!(matches!(
        inspected.extensions[0].state,
        ExtensionState::Disabled
    ));
    assert_eq!(inspected.extensions[0].state, ExtensionState::Disabled);
    let context = op(&inspected, ProviderOperation::SetContextSize);
    assert!(matches!(
        context.resolution.availability,
        Availability::RequiresOptionalExtension { .. }
    ));
    assert!(!context.verified);

    // Native Ollama inspection remains intact and uses adapter-declared provenance.
    let ollama = ProviderConnection::new("ollama-local", "http://127.0.0.1:11434");
    let ollama_id = ollama.id.clone();
    let mut catalogue = std::mem::take(&mut model.settings.agent.model_catalog);
    model.add_connection_to(&mut catalogue, ollama).unwrap();
    model.settings.agent.model_catalog = catalogue;
    let native = model
        .provider_capability_inspection(&ollama_id, None)
        .unwrap();
    let native_generate = op(&native, ProviderOperation::Generate);
    assert!(native_generate.resolution.is_supported());
    assert_eq!(
        native_generate.resolution.provenance,
        Provenance::AdapterDeclared
    );
    assert_eq!(native.adapter_id, "builtin:ollama");
    assert_eq!(native.definition.state, DefinitionState::NotDeclared);
    assert!(native.extensions.is_empty());
}

#[test]
fn passive_inspection_is_offline_and_temporary_unavailability_preserves_history() {
    let mut server = FixtureServer::start(FixtureMode::stream_with_usage());
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let profile_path = profile.path();
    let mut settings = Settings {
        language: "en".into(),
        ..Settings::default()
    };
    settings.agent.allow_remote_models = true;
    let mut model = boot(profile_path, workspace.path(), settings);
    model.unlock_secrets("fixture-passphrase").unwrap();
    let mut connection = ProviderConnection::new("generic", &server.base_url);
    connection.kind = ProviderKind::OpenAiCompatible;
    connection.base_url = server.base_url.clone();
    connection.manual_models = vec![MODEL.into()];
    let connection_id = connection.id.clone();
    let mut catalogue = std::mem::take(&mut model.settings.agent.model_catalog);
    model.add_connection_to(&mut catalogue, connection).unwrap();
    model.settings.agent.model_catalog = catalogue;
    let model_profile = add_manual_live(&mut model, &connection_id, MODEL);

    assert!(
        verify(&mut model, &connection_id, None, false)
            .step("metadata_listing")
            .is_some_and(|s| s.ok)
    );
    let before = server.state.request_count();
    let passive = model
        .provider_capability_inspection(&connection_id, Some(&model_profile))
        .unwrap();
    assert!(passive.passive);
    assert_eq!(
        server.state.request_count(),
        before,
        "passive inspection must not contact the provider"
    );
    assert_eq!(
        op(&passive, ProviderOperation::ListModels).verification,
        VerificationStatus::Verified
    );

    // The endpoint becomes temporarily unreachable: history remains verified, current availability
    // is reported separately, and a failed metadata attempt is health evidence, not "unsupported".
    server.stop();
    let connection_now = find_connection(&model, &connection_id);
    let error = model.test_provider_connection(&connection_now).unwrap_err();
    assert!(
        error.contains("not running") || error.contains("unreachable") || error.contains("failed"),
        "{error}"
    );
    let offline = model
        .provider_capability_inspection(&connection_id, Some(&model_profile))
        .unwrap();
    let listing = op(&offline, ProviderOperation::ListModels);
    assert_eq!(listing.verification, VerificationStatus::Verified);
    assert!(listing.verified, "historical compatibility is not erased");
    assert!(
        listing
            .evidence
            .as_ref()
            .is_some_and(|evidence| evidence.fresh)
    );
    assert!(matches!(
        listing.effective_availability,
        Availability::TemporarilyUnavailable { .. }
    ));
    assert!(
        offline
            .health
            .as_ref()
            .is_some_and(|health| health.fresh && !health.reachable)
    );

    // The same endpoint returns: current availability recovers while evidence stays valid.
    assert!(server.restart(FixtureMode::stream_with_usage()));
    let connection_now = find_connection(&model, &connection_id);
    assert!(model.test_provider_connection(&connection_now).is_ok());
    let online = model
        .provider_capability_inspection(&connection_id, Some(&model_profile))
        .unwrap();
    assert!(
        online
            .health
            .as_ref()
            .is_some_and(|health| health.fresh && health.reachable)
    );
    assert!(matches!(
        op(&online, ProviderOperation::ListModels).effective_availability,
        Availability::Supported
    ));
    assert_eq!(
        op(&online, ProviderOperation::ListModels).verification,
        VerificationStatus::Verified
    );

    // The evidence file never contains the synthetic API key used nowhere near the store.
    let mut store = ProviderEvidenceStore::load(&model.provider_evidence_path());
    assert!(!store.entries.is_empty());
    store.retain_connections(std::slice::from_ref(&connection_id));
    let text = serde_json::to_string(&store).unwrap();
    for secret in [SECRET_ONE, SECRET_TWO, SECRET_MODEL] {
        assert!(!text.contains(secret));
    }
    // Sanity: an evidence entry carries the operation, connection, model and source.
    let entry: &CapabilityEvidence = store.entries.first().unwrap();
    assert_eq!(entry.connection_id, connection_id);
    assert!(entry.adapter_id.starts_with("builtin:"));
    assert!(entry.explanation.len() <= rc_core::provider_evidence::MAX_EXPLANATION_CHARS + 1);
    assert!(
        entry.status == EvidenceStatus::Verified || entry.status == EvidenceStatus::NotObserved
    );
    let _ = AdapterImplementation::Unknown;
}

#[test]
fn cli_capabilities_and_opt_in_verification_use_the_same_service_and_preserve_operations_json() {
    use std::process::Command;

    let server = FixtureServer::start(FixtureMode::stream_with_usage());
    let profile = tempfile::tempdir().unwrap();
    let profile_path = profile.path();
    let mut settings = Settings {
        language: "en".into(),
        ..Settings::default()
    };
    settings.agent.allow_remote_models = true;
    let connection = ProviderConnection {
        id: "cli-generic".into(),
        kind: ProviderKind::OpenAiCompatible,
        base_url: server.base_url.clone(),
        manual_models: vec![MODEL.into()],
        ..ProviderConnection::default()
    };
    let model_profile = ModelProfile {
        id: "cli-generic:small".into(),
        connection_id: "cli-generic".into(),
        model_id: MODEL.into(),
        enabled: true,
        capabilities: [rc_core::model_catalog::Capability::Text]
            .into_iter()
            .collect(),
        ..ModelProfile::default()
    };
    settings.agent.model_catalog.connections.push(connection);
    settings.agent.model_catalog.models.push(model_profile);
    settings.save(&profile_path.join("settings.toml")).unwrap();

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rcommander"))
            .args(args)
            .env("RCOMMANDER_CONFIG_DIR", profile_path)
            .output()
            .unwrap()
    };
    let run_json = |args: &[&str]| -> Value {
        let output = run(args);
        assert!(
            output.status.success(),
            "{args:?} failed: stderr={} stdout={}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    };

    // Passive capabilities work offline with the same report shape as the GUI.
    let before = run_json(&[
        "providers",
        "capabilities",
        "cli-generic",
        "cli-generic:small",
        "--json",
    ]);
    assert_eq!(before["ok"], true);
    assert_eq!(before["passive"], true);
    assert_eq!(before["connection"], "cli-generic");
    let row = |value: &Value, operation: &str| -> Value {
        value["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["operation"] == operation)
            .cloned()
            .unwrap()
    };
    let listing = row(&before, "list_models");
    assert_eq!(listing["verification"], "declared_unverified");
    assert_eq!(listing["verified"], false);
    assert_eq!(listing["provenance"], "adapter_declared");
    assert_eq!(listing["adapter_implementation"], "implemented");
    assert_eq!(
        listing["supplier"]["source_id"],
        "builtin:openai-compatible"
    );
    let tools = row(&before, "tool_calling");
    assert_eq!(tools["adapter_implementation"], "not_implemented");
    assert_eq!(tools["effective_availability"], "unsupported");
    let generation = row(&before, "generate");
    assert_eq!(generation["verification"], "declared_unverified");
    assert_eq!(generation["model_specific"], true);

    // Old `providers operations` JSON keys remain present and compatible.
    let operations = run_json(&[
        "providers",
        "operations",
        "cli-generic",
        "cli-generic:small",
        "--json",
    ]);
    assert_eq!(operations["ok"], true);
    assert_eq!(operations["connection"], "cli-generic");
    assert_eq!(row(&operations, "generate")["availability"], "supported");
    assert_eq!(row(&operations, "generate")["verified"], false);
    assert_eq!(
        row(&operations, "generate")["provenance"],
        "adapter_declared"
    );
    assert!(row(&operations, "generate")["supplier"].is_object());

    // Headless passive diagnosis and the dynamic guide tree never contact the provider.
    let requests_before = server.state.request_count();
    let diagnosis = run_json(&[
        "providers",
        "diagnosis",
        "cli-generic",
        "cli-generic:small",
        "--json",
    ]);
    assert_eq!(diagnosis["ok"], true);
    assert_eq!(diagnosis["passive"], true);
    assert_eq!(diagnosis["connection"], "cli-generic");
    assert!(diagnosis["stages"].as_array().unwrap().len() >= 10);
    assert_eq!(diagnosis["facts"]["price_known"], Value::Null);
    assert_eq!(diagnosis["facts"]["vram_available_bytes"], Value::Null);
    let tree = run_json(&["providers", "guide-tree", "--json"]);
    assert_eq!(tree["ok"], true);
    assert_eq!(tree["passive"], true);
    assert!(
        tree["chapters"]
            .as_array()
            .unwrap()
            .iter()
            .any(|chapter| chapter["id"] == "provider:cli-generic"
                && chapter["connection_id"] == "cli-generic")
    );
    assert_eq!(server.state.request_count(), requests_before);

    // Opt-in metadata verification contacts only the model list and records evidence.
    let verified = run_json(&["providers", "verify", "cli-generic", "--json"]);
    assert_eq!(verified["ok"], true);
    assert_eq!(verified["metadata_only"], true);
    assert_eq!(verified["steps"][0]["step"], "metadata_listing");
    assert_eq!(verified["steps"][0]["ok"], true);
    let after = run_json(&[
        "providers",
        "capabilities",
        "cli-generic",
        "cli-generic:small",
        "--json",
    ]);
    let listing = row(&after, "list_models");
    assert_eq!(listing["verification"], "verified");
    assert_eq!(listing["verified"], true);
    assert_eq!(listing["evidence"]["source"], "provider_listing");
    let generation = row(&after, "generate");
    assert_eq!(generation["verification"], "declared_unverified");

    // Generation verification needs an explicit model, is bounded and records independent facts.
    let refused = run(&[
        "providers",
        "verify",
        "cli-generic",
        "--generation",
        "--allow-remote",
        "--json",
    ]);
    assert!(!refused.status.success());
    let generated = run_json(&[
        "providers",
        "verify",
        "cli-generic",
        "cli-generic:small",
        "--generation",
        "--allow-remote",
        "--json",
    ]);
    assert_eq!(generated["ok"], true);
    assert_eq!(generated["metadata_only"], false);
    assert_eq!(generated["scope"]["max_output_tokens"], 16);
    assert!(generated["evidence_recorded"].as_u64().unwrap() >= 3);
    let after_generation = run_json(&[
        "providers",
        "capabilities",
        "cli-generic",
        "cli-generic:small",
        "--json",
    ]);
    assert_eq!(
        row(&after_generation, "generate")["verification"],
        "verified"
    );
    assert_eq!(row(&after_generation, "stream")["verification"], "verified");
    assert_eq!(
        row(&after_generation, "get_usage")["verification"],
        "verified"
    );
    let _ = generated;
}

// ---- Milestone 2B: background verification, dynamic chapters and repairs ----

fn generic_fixture_model(
    server: &FixtureServer,
    profile: &Path,
    workspace: &Path,
    with_model: bool,
) -> Model {
    let connection = ProviderConnection {
        id: "fixture".into(),
        kind: ProviderKind::OpenAiCompatible,
        base_url: server.base_url.clone(),
        requires_auth: Some(false),
        dynamic_models: Some(true),
        manual_models: if with_model {
            vec![MODEL.to_string()]
        } else {
            Vec::new()
        },
        ..ProviderConnection::default()
    };
    let mut settings = Settings::default();
    settings.agent.model_catalog.connections.push(connection);
    let mut model = boot(profile, workspace, settings);
    if with_model {
        let _ = add_manual_live(&mut model, "fixture", MODEL);
    }
    model
}

#[test]
fn background_verification_finishes_cancels_and_discards_late_results_after_endpoint_change() {
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut fast = FixtureMode::stream_with_usage();
    fast.delay_ms = 0;
    let server = FixtureServer::start(fast);
    let mut model = generic_fixture_model(&server, profile.path(), workspace.path(), true);

    model
        .start_provider_verification("fixture", None, VerificationScope::metadata_only(), false)
        .unwrap();
    assert!(model.provider_verification_active());
    let mut finished = false;
    for _ in 0..120 {
        if model.poll_provider_verification() {
            finished = true;
            break;
        }
        sleep(Duration::from_millis(25));
    }
    assert!(finished, "metadata verification must finish");
    let view = model.provider_verification_view().unwrap();
    assert_eq!(
        view.state,
        rcommander::model::provider_verification_job::ProviderVerificationState::Finished
    );
    let report = view.report.unwrap();
    assert!(
        report
            .steps
            .iter()
            .any(|step| step.step == "metadata_listing" && step.ok)
    );
    assert!(!model.provider_verification_active());

    // A second concurrent run is refused while one is already active.
    let mut slow = FixtureMode::stream_with_usage();
    slow.delay_ms = 400;
    server.set_mode(slow.clone());
    model
        .start_provider_verification("fixture", None, VerificationScope::metadata_only(), false)
        .unwrap();
    assert!(
        model
            .start_provider_verification("fixture", None, VerificationScope::metadata_only(), false)
            .is_err()
    );
    model.cancel_provider_verification();
    let cancelled = model.provider_verification_view().unwrap();
    assert_eq!(
        cancelled.state,
        rcommander::model::provider_verification_job::ProviderVerificationState::CancelRequested
    );
    assert!(!model.provider_verification_active());
    // The late worker result is ignored and only confirms that the worker stopped.
    let mut stopped = false;
    for _ in 0..300 {
        if model.poll_provider_verification()
            && model
                .provider_verification_view()
                .is_some_and(|view| {
                    view.state
                        == rcommander::model::provider_verification_job::ProviderVerificationState::Stopped
                })
        {
            stopped = true;
            break;
        }
        sleep(Duration::from_millis(10));
    }
    assert!(stopped);
    assert!(!model.poll_provider_verification());

    // Changing the endpoint while verification is running makes the result stale.
    model
        .start_provider_verification("fixture", None, VerificationScope::metadata_only(), false)
        .unwrap();
    model.settings.agent.model_catalog.connections[0].base_url = "http://127.0.0.1:9/v1".into();
    let mut done = false;
    for _ in 0..120 {
        if model.poll_provider_verification() {
            done = true;
            break;
        }
        sleep(Duration::from_millis(25));
    }
    assert!(done);
    let stale = model.provider_verification_view().unwrap();
    assert_eq!(
        stale.state,
        rcommander::model::provider_verification_job::ProviderVerificationState::Stale
    );
    assert!(stale.message.to_lowercase().contains("discard") || stale.message.contains("zahozen"));
}

#[test]
fn applied_repair_round_trip_and_stale_refusal_use_configuration_receipts() {
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let connection = ProviderConnection {
        id: "ollama".into(),
        kind: ProviderKind::Ollama,
        base_url: "not-a-valid-url".into(),
        ..ProviderConnection::default()
    };
    let mut settings = Settings::default();
    settings.agent.model_catalog.connections.push(connection);
    let mut model = boot(profile.path(), workspace.path(), settings);
    let (diagnosis, repairs) = model.provider_repairs("ollama", None).unwrap();
    assert_eq!(diagnosis.first_blocker.as_deref(), Some("configuration"));
    let repair = repairs
        .iter()
        .find(|repair| repair.kind == rc_runtime::provider_diagnostics::RepairKind::FixEndpoint)
        .expect("endpoint repair");
    assert!(!repair.is_stale(&model.settings));
    let original = model.settings.agent.model_catalog.connections[0]
        .base_url
        .clone();
    model
        .apply_provider_repair(repair)
        .unwrap()
        .expect("receipt");
    assert_eq!(
        model.settings.agent.model_catalog.connections[0].base_url,
        ProviderKind::Ollama.default_url()
    );
    model.revert_provider_repair().unwrap();
    assert_eq!(
        model.settings.agent.model_catalog.connections[0].base_url,
        original
    );

    // A proposal prepared before a configuration change is refused as Stale, with no mutation.
    let (_, repairs) = model.provider_repairs("ollama", None).unwrap();
    let stale = repairs
        .iter()
        .find(|repair| repair.kind == rc_runtime::provider_diagnostics::RepairKind::FixEndpoint)
        .expect("endpoint repair");
    model.settings.language = "cs".into();
    let before = model.settings.agent.model_catalog.connections[0]
        .base_url
        .clone();
    assert_eq!(
        model.apply_provider_repair(stale),
        Err(rc_runtime::configuration::ConfigError::Stale)
    );
    assert_eq!(
        model.settings.agent.model_catalog.connections[0].base_url,
        before
    );
}

#[test]
fn declarative_package_chapter_appears_after_install_without_recompiling_host() {
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let definition_dir = profile.path().join("providers");
    std::fs::create_dir_all(&definition_dir).unwrap();
    std::fs::write(
        definition_dir.join("fixture-provider.json"),
        r#"{"name":"fixture-provider","engine":"openai","display_name":"Fixture Provider","base_url":"http://127.0.0.1:4321/v1","requires_auth":false,"supports_streaming":true,"dynamic_models":false,"models":[{"name":"small","context_limit":4096}]}"#,
    )
    .unwrap();
    let package_dir = profile
        .path()
        .join("plugins")
        .join("providers")
        .join("fixture-extension");
    std::fs::create_dir_all(&package_dir).unwrap();
    std::fs::write(
        package_dir.join(PROVIDER_PLUGIN_MANIFEST),
        r#"
schema_version = 1

[plugin]
id = "fixture.extension"
name = "Fixture data-only extension"
version = "1.0.0"
kind = "declarative"

[compatibility]
api_version = 1

[defines]
id = "fixture-provider"
display_name = "Fixture Provider"
protocol = "openai_chat"
base_url = "http://127.0.0.1:4321/v1"
requires_auth = false
dynamic_models = false

[contribution]
priority = 10

[[contribution.operations]]
operation = "generate"

[[setup.chapter]]
id = "performance"
title = "Fixture performance chapter"
description = "Added after installation without recompiling the host"
level = "advanced"
search_terms = ["vram", "fixture"]
"#,
    )
    .unwrap();
    let connection = ProviderConnection {
        id: "fixture-instance".into(),
        kind: ProviderKind::OpenAiCompatible,
        base_url: "http://127.0.0.1:4321/v1".into(),
        definition_id: Some("fixture-provider".into()),
        manual_models: vec!["small".into()],
        ..ProviderConnection::default()
    };
    let mut settings = Settings::default();
    settings.agent.model_catalog.connections.push(connection);
    let model = boot(profile.path(), workspace.path(), settings);
    let tree = model.provider_guide_tree();
    let chapter = tree
        .find("plugin:fixture.extension:performance")
        .expect("installed plugin chapter");
    assert!(chapter.declarative);
    assert_eq!(chapter.connection_id.as_deref(), Some("fixture-instance"));
    assert_eq!(chapter.title, "Fixture performance chapter");
    assert!(
        tree.search("vram", rc_runtime::configuration::ConfigLevel::Advanced)
            .iter()
            .any(|node| node.id == "plugin:fixture.extension:performance")
    );
}

#[test]
fn localmaxxer_existing_model_is_diagnosed_passively_without_starting_or_downloading() {
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let bin_dir = profile.path().join("bin");
    let models_dir = profile.path().join("models");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&models_dir).unwrap();
    let executable = bin_dir.join(if cfg!(windows) {
        "lmx-engine.exe"
    } else {
        "lmx-engine"
    });
    std::fs::write(&executable, b"fixture").unwrap();
    std::fs::write(
        models_dir.join("qwen-fixture.gguf"),
        b"fixture weights pointer",
    )
    .unwrap();
    let connection = ProviderConnection {
        id: "lmx-local".into(),
        kind: ProviderKind::LocalMaxxer,
        executable: Some(executable.to_string_lossy().to_string()),
        models_dir: Some(models_dir.to_string_lossy().to_string()),
        manual_models: vec!["qwen-fixture".into()],
        dynamic_models: Some(false),
        ..ProviderConnection::default()
    };
    let model_profile = ModelProfile {
        id: "lmx-local:qwen-fixture".into(),
        connection_id: "lmx-local".into(),
        model_id: "qwen-fixture".into(),
        enabled: true,
        local: true,
        context_tokens: Some(8192),
        capabilities: [rc_core::model_catalog::Capability::Text]
            .into_iter()
            .collect(),
        ..ModelProfile::default()
    };
    let mut settings = Settings::default();
    settings.agent.model_catalog.connections.push(connection);
    settings.agent.model_catalog.models.push(model_profile);
    let model = boot(profile.path(), workspace.path(), settings);
    let diagnosis = model
        .provider_diagnosis("lmx-local", Some("lmx-local:qwen-fixture"))
        .unwrap();
    let program = diagnosis.stage("program_service").unwrap();
    assert_eq!(
        program.status,
        rc_runtime::provider_diagnostics::DiagnosticStatus::Ok
    );
    let model_stage = diagnosis.stage("model").unwrap();
    assert_eq!(
        model_stage.status,
        rc_runtime::provider_diagnostics::DiagnosticStatus::Ok
    );
    assert_eq!(diagnosis.facts.configured_context, Some(8192));
    assert_eq!(diagnosis.facts.architectural_context, None);
    assert!(diagnosis.facts.price_known.is_none());
    // No duplicate download or executable repair is proposed for an existing model.
    let (_, repairs) = model
        .provider_repairs("lmx-local", Some("lmx-local:qwen-fixture"))
        .unwrap();
    assert!(repairs.iter().all(|repair| {
        !matches!(
            repair.kind,
            rc_runtime::provider_diagnostics::RepairKind::SetExecutable
                | rc_runtime::provider_diagnostics::RepairKind::SetModelsDirectory
        )
    }));
    // Only the fixture file exists; no engine process or desktop application was started.
    assert_eq!(std::fs::read_dir(&bin_dir).unwrap().count(), 1);
}

// ---- Milestone 2B.1: background discovery, shared resources and attempt races ----

const GIB: u64 = 1_073_741_824;

fn inference_chat_requests(server: &FixtureServer) -> usize {
    server
        .state
        .requests()
        .iter()
        .filter(|request| request.path == "/v1/chat/completions")
        .count()
}

fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        sleep(Duration::from_millis(10));
    }
    condition()
}

fn local_strata_fixture_model(
    server: &FixtureServer,
    profile: &Path,
    workspace: &Path,
    weights_bytes: Option<u64>,
    available_vram_bytes: u64,
) -> Model {
    let connection = ProviderConnection {
        id: "fixture".into(),
        kind: ProviderKind::LlamaCpp,
        base_url: server.base_url.clone(),
        requires_auth: Some(false),
        manual_models: vec![MODEL.to_string()],
        ..ProviderConnection::default()
    };
    let mut settings = Settings {
        language: "en".into(),
        ..Settings::default()
    };
    settings.agent.allow_remote_models = false;
    settings.agent.model_catalog.connections.push(connection);
    let mut model = boot(profile, workspace, settings);
    let _ = add_manual_live(&mut model, "fixture", MODEL);
    edit_live(&mut model, |catalogue| {
        if let Some(profile) = catalogue
            .models
            .iter_mut()
            .find(|profile| profile.connection_id == "fixture" && profile.model_id == MODEL)
        {
            profile.context_tokens = Some(8192);
            if let Some(size_bytes) = weights_bytes {
                profile.observed = Some(rc_core::model_catalog::ObservedMetadata {
                    observed_at: 100,
                    capabilities: BTreeSet::new(),
                    unmapped: BTreeSet::new(),
                    parameters: Some("fixture".into()),
                    size_bytes: Some(size_bytes),
                    context_tokens: NonZeroU64::new(8192),
                    digest: None,
                });
            }
        }
    });
    model.resource_snapshot_override =
        Some(rc_runtime::resource_coordination::ResourceSnapshot::known(
            64 * GIB,
            32 * GIB,
            Some(8 * GIB),
            Some(available_vram_bytes),
        ));
    model.resource_clock_override = Some(1_000);
    model
}

fn competitor_reservation(model: &Model, vram_bytes: u64) -> u64 {
    let snapshot = model.resource_snapshot();
    let mut coordinator = model.resource_coordinator.lock().unwrap();
    coordinator
        .admit(
            &snapshot,
            rc_runtime::resource_coordination::ReservationRequest {
                owner: "owner".into(),
                agent: Some("chat".into()),
                workload_id: Some("chat-generation".into()),
                provider: "strata".into(),
                engine: "strata".into(),
                model: "fixture:small".into(),
                gpu_device: None,
                estimated_ram_bytes: GIB,
                estimated_vram_bytes: vram_bytes,
                context_tokens: Some(8192),
                may_use_cpu: true,
            },
            1_001,
        )
        .expect("competitor fits fixture snapshot")
        .id
}

fn active_reservations(model: &Model) -> usize {
    model.resource_coordinator.lock().unwrap().active().count()
}

#[test]
fn setup_guide_resource_lines_show_live_reservations_from_the_shared_coordinator() {
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let server = FixtureServer::start(FixtureMode::stream_with_usage());
    let model = local_strata_fixture_model(
        &server,
        profile.path(),
        workspace.path(),
        Some(512 * 1024 * 1024),
        3 * GIB,
    );
    let _id = competitor_reservation(&model, GIB);
    let lines = model.guide_resource_lines().join("\n");
    assert!(
        lines.contains("chat-generation"),
        "the Guide must expose the real live reservation scope: {lines}"
    );
    assert!(
        lines.contains("process"),
        "the process-local boundary must be explicit: {lines}"
    );
}

#[test]
fn background_discovery_is_responsive_coalesces_duplicate_clicks_and_cancels_late_results() {
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let gate = TestGate::new();
    let mut mode = FixtureMode::stream_with_usage();
    mode.gate = Some(gate.clone());
    let server = FixtureServer::start(mode);
    let mut model = generic_fixture_model(&server, profile.path(), workspace.path(), false);

    let started = Instant::now();
    assert_eq!(
        model.discover_models_background("fixture"),
        CommandOutcome::Ok
    );
    assert!(
        started.elapsed() < Duration::from_millis(250),
        "starting discovery must return immediately"
    );
    assert!(wait_until(Duration::from_secs(2), || {
        server.state.request_count() >= 1
    }));
    assert_eq!(server.state.request_count(), 1);

    // Duplicate clicks while the same listing is running start no second HTTP call.
    let duplicate = Instant::now();
    assert!(model.start_provider_discovery("fixture").is_ok());
    assert!(duplicate.elapsed() < Duration::from_millis(200));
    assert_eq!(server.state.request_count(), 1);

    // File-panel work remains usable while the listing is still held open by the fixture.
    let panel = Instant::now();
    model.refresh_active();
    assert!(
        panel.elapsed() < Duration::from_millis(300),
        "file panel work must not wait for the listing worker"
    );
    // A passive resource overview never triggers provider I/O either.
    let _ = model.guide_resource_lines();
    assert_eq!(server.state.request_count(), 1);

    model.cancel_provider_discovery("fixture");
    let cancelling = model.provider_discovery_view("fixture").unwrap();
    assert_eq!(cancelling.state, ProviderDiscoveryState::CancelRequested);
    assert!(!cancelling.message.is_empty());
    gate.release();
    assert!(wait_until(Duration::from_secs(2), || {
        model.poll_provider_discovery()
            && model
                .provider_discovery_view("fixture")
                .is_some_and(|view| view.state == ProviderDiscoveryState::Stopped)
    }));
    assert_eq!(server.state.request_count(), 1);
    assert!(
        model.settings.agent.model_catalog.models.is_empty(),
        "a cancelled attempt must not merge its late listing"
    );
}

#[test]
fn discovery_failure_is_honest_and_stale_or_superseded_results_never_merge() {
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut server = FixtureServer::start(FixtureMode::stream_with_usage());
    let mut model = generic_fixture_model(&server, profile.path(), workspace.path(), true);
    server.stop();
    assert!(model.start_provider_discovery("fixture").is_ok());
    assert!(wait_until(Duration::from_secs(3), || {
        let changed = model.poll_provider_discovery();
        changed
            && model
                .provider_discovery_view("fixture")
                .is_some_and(|view| !view.state.active())
    }));
    let failed = model.provider_discovery_view("fixture").unwrap();
    assert_eq!(failed.state, ProviderDiscoveryState::Failed);
    let manual_id = model
        .settings
        .agent
        .model_catalog
        .models
        .iter()
        .find(|profile| profile.model_id == MODEL)
        .map(|profile| profile.id.clone());
    assert!(
        manual_id.is_some(),
        "failed discovery must retain the existing manual model"
    );
    if let Some(manual_id) = manual_id {
        assert!(
            rc_core::providers::resolve(&model.settings.agent.model_catalog, &manual_id).is_ok(),
            "the retained manual model must remain usable and selected after unsupported discovery"
        );
    }
    assert!(
        model.settings.agent.model_catalog.connections[0]
            .manual_models
            .iter()
            .any(|model| model == MODEL),
        "owner's manual model choice survives the failed listing"
    );
    assert!(
        server.restart(FixtureMode::stream_with_usage()),
        "fixture server must come back for the next part"
    );

    // Stale target: changing the connection while the listing is in flight discards its result.
    let gate = TestGate::new();
    let mut mode = FixtureMode::stream_with_usage();
    mode.gate = Some(gate.clone());
    server.set_mode(mode);
    let before = model.settings.agent.model_catalog.models.len();
    let before_stale = server.state.request_count();
    assert!(model.start_provider_discovery("fixture").is_ok());
    assert!(wait_until(Duration::from_secs(2), || {
        server.state.request_count() > before_stale
    }));
    edit_live(&mut model, |catalogue| {
        catalogue.connections[0].dynamic_models = Some(false);
    });
    gate.release();
    assert!(wait_until(Duration::from_secs(2), || {
        let changed = model.poll_provider_discovery();
        changed
            && model
                .provider_discovery_view("fixture")
                .is_some_and(|view| view.state == ProviderDiscoveryState::Stale)
    }));
    assert_eq!(model.settings.agent.model_catalog.models.len(), before);

    // Cancel A, immediately retry B. A's late result is ignored and cannot remove B's merge.
    let gate = TestGate::new();
    let mut slow = FixtureMode::stream_with_usage();
    slow.gate = Some(gate.clone());
    server.set_mode(slow);
    edit_live(&mut model, |catalogue| {
        catalogue.connections[0].dynamic_models = Some(true);
    });
    assert!(model.start_provider_discovery("fixture").is_ok());
    let before_a = server.state.request_count();
    assert!(wait_until(Duration::from_secs(2), || {
        server.state.request_count() > before_a
    }));
    model.cancel_provider_discovery("fixture");
    server.set_mode(FixtureMode::stream_with_usage());
    assert!(model.start_provider_discovery("fixture").is_ok());
    assert!(wait_until(Duration::from_secs(3), || {
        let changed = model.poll_provider_discovery();
        changed
            && model
                .provider_discovery_view("fixture")
                .is_some_and(|view| view.state == ProviderDiscoveryState::Finished)
    }));
    assert!(
        model
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .any(|profile| profile.model_id == "other"),
        "the new attempt's listing must be merged"
    );
    gate.release();
    sleep(Duration::from_millis(120));
    assert!(!model.poll_provider_discovery());
    let after_a = model.provider_discovery_view("fixture").unwrap();
    assert_eq!(after_a.state, ProviderDiscoveryState::Finished);
    assert!(
        model
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .any(|profile| profile.model_id == "other"),
        "the old worker must not overwrite or remove the new attempt's catalogue result"
    );
}

#[test]
fn local_verification_wait_blocks_without_inference_reserves_once_and_dispatches_once() {
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let server = FixtureServer::start(FixtureMode::stream_with_usage());
    let mut model = local_strata_fixture_model(
        &server,
        profile.path(),
        workspace.path(),
        Some(512 * 1024 * 1024),
        3 * GIB,
    );
    let competitor = competitor_reservation(&model, 2 * GIB);
    model
        .start_provider_verification(
            "fixture",
            Some(MODEL),
            VerificationScope::bounded_generation(false),
            false,
        )
        .unwrap();
    let blocked = model.provider_verification_view().unwrap();
    assert_eq!(blocked.route, VerificationRoute::LocalInference);
    assert_eq!(blocked.state, ProviderVerificationState::Blocked);
    assert!(matches!(
        blocked.block,
        Some(VerificationAdmissionBlock::Resource(_))
    ));
    assert_eq!(blocked.choices.len(), 3);
    assert_eq!(inference_chat_requests(&server), 0);
    assert_eq!(active_reservations(&model), 1);

    model.wait_provider_verification().unwrap();
    let waiting = model.provider_verification_view().unwrap();
    assert_eq!(waiting.state, ProviderVerificationState::WaitingResource);
    assert!(waiting.waiting_until.is_some());
    assert_eq!(active_reservations(&model), 1);
    assert_eq!(inference_chat_requests(&server), 0);

    // First wake is still blocked: one check runs, no inference request is made.
    model.resource_clock_override = Some(1_001);
    assert!(model.poll_provider_verification());
    assert_eq!(
        model.provider_verification_view().unwrap().state,
        ProviderVerificationState::WaitingResource
    );
    assert_eq!(inference_chat_requests(&server), 0);
    assert_eq!(active_reservations(&model), 1);

    {
        let mut coordinator = model.resource_coordinator.lock().unwrap();
        coordinator.release(competitor, 1_002);
    }
    model.resource_clock_override = Some(1_010);
    assert!(model.poll_provider_verification());
    // Duplicate polls at the same instant cannot admit/dispatch twice.
    let _ = model.poll_provider_verification();
    let mut finished = false;
    for _ in 0..300 {
        if model.poll_provider_verification()
            && model
                .provider_verification_view()
                .is_some_and(|view| view.state == ProviderVerificationState::Finished)
        {
            finished = true;
            break;
        }
        sleep(Duration::from_millis(10));
    }
    assert!(finished, "woken verification must finish");
    assert_eq!(inference_chat_requests(&server), 1);
    assert!(wait_until(Duration::from_secs(2), || {
        active_reservations(&model) == 0
    }));
}

#[test]
fn deferred_and_cancelled_verifications_never_dispatch_automatically() {
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let server = FixtureServer::start(FixtureMode::stream_with_usage());
    let mut model = local_strata_fixture_model(
        &server,
        profile.path(),
        workspace.path(),
        Some(512 * 1024 * 1024),
        3 * GIB,
    );
    let mut competitor = competitor_reservation(&model, 2 * GIB);
    model
        .start_provider_verification(
            "fixture",
            Some(MODEL),
            VerificationScope::bounded_generation(false),
            false,
        )
        .unwrap();
    model.defer_provider_verification().unwrap();
    assert_eq!(
        model.provider_verification_view().unwrap().state,
        ProviderVerificationState::Deferred
    );
    {
        let mut coordinator = model.resource_coordinator.lock().unwrap();
        coordinator.release(competitor, 1_002);
    }
    model.resource_clock_override = Some(1_100);
    assert!(!model.poll_provider_verification());
    assert_eq!(inference_chat_requests(&server), 0);

    // Deferred is explicit: pressing Test inference again starts now that capacity is free.
    model
        .start_provider_verification(
            "fixture",
            Some(MODEL),
            VerificationScope::bounded_generation(false),
            false,
        )
        .unwrap();
    let mut finished = false;
    for _ in 0..300 {
        if model.poll_provider_verification()
            && model
                .provider_verification_view()
                .is_some_and(|view| view.state == ProviderVerificationState::Finished)
        {
            finished = true;
            break;
        }
        sleep(Duration::from_millis(10));
    }
    assert!(finished);
    assert_eq!(inference_chat_requests(&server), 1);

    // Cancel while waiting stops immediately and freeing capacity later changes nothing.
    competitor = competitor_reservation(&model, 2 * GIB);
    model
        .start_provider_verification(
            "fixture",
            Some(MODEL),
            VerificationScope::bounded_generation(false),
            false,
        )
        .unwrap();
    model.wait_provider_verification().unwrap();
    model.cancel_provider_verification();
    assert_eq!(
        model.provider_verification_view().unwrap().state,
        ProviderVerificationState::Stopped
    );
    {
        let mut coordinator = model.resource_coordinator.lock().unwrap();
        coordinator.release(competitor, 1_200);
    }
    model.resource_clock_override = Some(1_210);
    assert!(!model.poll_provider_verification());
    assert_eq!(inference_chat_requests(&server), 1);
    assert_eq!(active_reservations(&model), 0);
}

#[test]
fn waiting_verification_goes_stale_when_target_or_authorization_changes() {
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let server = FixtureServer::start(FixtureMode::stream_with_usage());
    let mut model = local_strata_fixture_model(
        &server,
        profile.path(),
        workspace.path(),
        Some(512 * 1024 * 1024),
        3 * GIB,
    );
    let competitor = competitor_reservation(&model, 2 * GIB);
    model
        .start_provider_verification(
            "fixture",
            Some(MODEL),
            VerificationScope::bounded_generation(false),
            false,
        )
        .unwrap();
    model.wait_provider_verification().unwrap();
    edit_live(&mut model, |catalogue| {
        catalogue.models[0].enabled = false;
    });
    {
        let mut coordinator = model.resource_coordinator.lock().unwrap();
        coordinator.release(competitor, 1_002);
    }
    model.resource_clock_override = Some(1_010);
    assert!(model.poll_provider_verification());
    assert_eq!(
        model.provider_verification_view().unwrap().state,
        ProviderVerificationState::Stale
    );
    assert_eq!(inference_chat_requests(&server), 0);
    assert_eq!(active_reservations(&model), 0);
}

#[test]
fn unknown_local_demand_is_explicit_and_offers_choices_without_inference() {
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let server = FixtureServer::start(FixtureMode::stream_with_usage());
    let mut model =
        local_strata_fixture_model(&server, profile.path(), workspace.path(), None, 3 * GIB);
    model
        .start_provider_verification(
            "fixture",
            Some(MODEL),
            VerificationScope::bounded_generation(false),
            false,
        )
        .unwrap();
    let view = model.provider_verification_view().unwrap();
    assert_eq!(view.state, ProviderVerificationState::Blocked);
    assert!(matches!(
        view.block,
        Some(VerificationAdmissionBlock::UnknownDemand { .. })
    ));
    assert_eq!(view.choices.len(), 3);
    assert!(
        view.demand
            .as_ref()
            .is_some_and(|demand| demand.ram_bytes.is_none())
    );
    assert_eq!(inference_chat_requests(&server), 0);
    assert_eq!(active_reservations(&model), 0);
}

#[test]
fn loopback_cloud_model_skips_local_resources_and_keeps_remote_permission_policy() {
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut mode = FixtureMode::stream_with_usage();
    mode.accept_cloud_model = true;
    let server = FixtureServer::start(mode);
    let connection = ProviderConnection {
        id: "fixture".into(),
        kind: ProviderKind::OpenAiCompatible,
        base_url: server.base_url.clone(),
        requires_auth: Some(false),
        dynamic_models: Some(true),
        manual_models: vec!["small-cloud".to_string()],
        ..ProviderConnection::default()
    };
    let mut settings = Settings {
        language: "en".into(),
        ..Settings::default()
    };
    settings.agent.allow_remote_models = false;
    settings.agent.model_catalog.connections.push(connection);
    let mut model = boot(profile.path(), workspace.path(), settings);
    let _ = add_manual_live(&mut model, "fixture", "small-cloud");
    edit_live(&mut model, |catalogue| {
        if let Some(profile) = catalogue
            .models
            .iter_mut()
            .find(|profile| profile.model_id == "small-cloud")
        {
            profile.context_tokens = Some(8192);
            profile.observed = Some(rc_core::model_catalog::ObservedMetadata {
                observed_at: 100,
                capabilities: BTreeSet::new(),
                unmapped: BTreeSet::new(),
                parameters: None,
                size_bytes: Some(512 * 1024 * 1024),
                context_tokens: NonZeroU64::new(8192),
                digest: None,
            });
        }
    });
    // No local memory would fit this snapshot; cloud routing must still not reserve it.
    model.resource_snapshot_override = Some(
        rc_runtime::resource_coordination::ResourceSnapshot::known(2 * GIB, 0, Some(GIB), Some(0)),
    );
    model.resource_clock_override = Some(1_000);
    assert!(
        model
            .start_provider_verification(
                "fixture",
                Some("small-cloud"),
                VerificationScope::bounded_generation(false),
                false,
            )
            .is_err(),
        "remote permission is still required even through loopback"
    );
    assert_eq!(inference_chat_requests(&server), 0);
    model.settings.agent.allow_remote_models = true;
    model
        .start_provider_verification(
            "fixture",
            Some("small-cloud"),
            VerificationScope::bounded_generation(false),
            false,
        )
        .unwrap();
    let started = model.provider_verification_view().unwrap();
    assert_eq!(started.route, VerificationRoute::CloudInference);
    assert_eq!(started.state, ProviderVerificationState::Running);
    assert_eq!(active_reservations(&model), 0);
    let mut finished = false;
    for _ in 0..300 {
        if model.poll_provider_verification()
            && model
                .provider_verification_view()
                .is_some_and(|view| view.state == ProviderVerificationState::Finished)
        {
            finished = true;
            break;
        }
        sleep(Duration::from_millis(10));
    }
    assert!(
        finished,
        "cloud verification should finish without local reservation"
    );
    assert_eq!(inference_chat_requests(&server), 1);
    assert_eq!(active_reservations(&model), 0);
}

#[test]
fn cancel_and_immediate_retry_keep_old_claim_until_worker_exits_and_never_mix_scratch() {
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let gate = TestGate::new();
    let mut slow = FixtureMode::stream_with_usage();
    slow.gate = Some(gate.clone());
    slow.plain_reply = "A-REPLY".into();
    let server = FixtureServer::start(slow);
    let mut model = local_strata_fixture_model(
        &server,
        profile.path(),
        workspace.path(),
        Some(2 * GIB),
        5 * GIB,
    );
    model
        .start_provider_verification(
            "fixture",
            Some(MODEL),
            VerificationScope::bounded_generation(false),
            false,
        )
        .unwrap();
    let first = model.provider_verification_view().unwrap();
    assert_eq!(first.state, ProviderVerificationState::Running);
    assert!(wait_until(Duration::from_secs(2), || {
        server.state.request_count() >= 1
    }));
    assert_eq!(active_reservations(&model), 1);

    model.cancel_provider_verification();
    assert_eq!(
        model.provider_verification_view().unwrap().state,
        ProviderVerificationState::CancelRequested
    );
    // The old worker is still alive (gate held), so its reservation is still active.
    let mut fast = FixtureMode::plain_without_usage();
    fast.plain_reply = "B-REPLY".into();
    server.set_mode(fast);
    model
        .start_provider_verification(
            "fixture",
            Some(MODEL),
            VerificationScope::bounded_generation(false),
            false,
        )
        .unwrap();
    let second = model.provider_verification_view().unwrap();
    assert!(second.attempt > first.attempt);
    assert_eq!(
        second.state,
        ProviderVerificationState::Blocked,
        "old running claim must block retry until its worker actually exits"
    );
    assert_eq!(active_reservations(&model), 1);
    model.wait_provider_verification().unwrap();

    gate.release();
    assert!(wait_until(Duration::from_secs(3), || {
        active_reservations(&model) == 0
    }));
    model.resource_clock_override = Some(1_010);
    assert!(model.poll_provider_verification());
    let mut finished = false;
    for _ in 0..300 {
        if model.poll_provider_verification()
            && model
                .provider_verification_view()
                .is_some_and(|view| view.state == ProviderVerificationState::Finished)
        {
            finished = true;
            break;
        }
        sleep(Duration::from_millis(10));
    }
    assert!(
        finished,
        "retried verification must run after old worker cleanup"
    );
    let retried = model.provider_verification_view().unwrap();
    assert_eq!(retried.attempt, second.attempt);
    assert!(
        retried
            .report
            .as_ref()
            .and_then(|report| report.step("inference"))
            .is_some_and(|step| step.ok),
        "the retried attempt's own inference result must survive: {:?}",
        retried.report
    );
    // The cancelled first worker was stopped before dispatch; only the retried attempt inferred.
    assert_eq!(inference_chat_requests(&server), 1);
    assert!(wait_until(Duration::from_secs(2), || {
        active_reservations(&model) == 0
    }));
    let leftovers: Vec<String> = std::fs::read_dir(profile.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with("provider-evidence-job-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "per-attempt scratch files must be cleaned up: {leftovers:?}"
    );
}

#[test]
fn cancelled_metadata_attempt_cannot_overwrite_or_remove_retried_evidence() {
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let gate = TestGate::new();
    let mut slow = FixtureMode::stream_with_usage();
    slow.gate = Some(gate.clone());
    let server = FixtureServer::start(slow);
    let mut model = generic_fixture_model(&server, profile.path(), workspace.path(), true);
    model
        .start_provider_verification("fixture", None, VerificationScope::metadata_only(), false)
        .unwrap();
    let first = model.provider_verification_view().unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        server.state.request_count() >= 1
    }));
    model.cancel_provider_verification();
    server.set_mode(FixtureMode::stream_with_usage());
    model
        .start_provider_verification("fixture", None, VerificationScope::metadata_only(), false)
        .unwrap();
    let second = model.provider_verification_view().unwrap();
    assert!(second.attempt > first.attempt);
    let mut finished = false;
    for _ in 0..300 {
        if model.poll_provider_verification()
            && model
                .provider_verification_view()
                .is_some_and(|view| view.state == ProviderVerificationState::Finished)
        {
            finished = true;
            break;
        }
        sleep(Duration::from_millis(10));
    }
    assert!(finished);
    let evidence_after_second =
        std::fs::read_to_string(model.provider_evidence_path()).unwrap_or_default();
    gate.release();
    assert!(wait_until(Duration::from_secs(3), || {
        server.state.request_count() >= 2
    }));
    // Wait for an explicit completion condition (the cancelled worker drops its ScratchGuard
    // after its late result returns) instead of assuming a fixed shutdown latency.
    assert!(
        wait_until(Duration::from_secs(5), || {
            std::fs::read_dir(profile.path())
                .map(|entries| {
                    entries.filter_map(Result::ok).all(|entry| {
                        !entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with("provider-evidence-job-")
                    })
                })
                .unwrap_or(false)
        }),
        "the cancelled metadata worker must finish and remove its scratch file"
    );
    assert!(!model.poll_provider_verification());
    let after_late_first = model.provider_verification_view().unwrap();
    assert_eq!(after_late_first.attempt, second.attempt);
    assert_eq!(after_late_first.state, ProviderVerificationState::Finished);
    let evidence_after_late =
        std::fs::read_to_string(model.provider_evidence_path()).unwrap_or_default();
    assert_eq!(
        evidence_after_late, evidence_after_second,
        "the cancelled attempt's late result must not change or remove the new evidence"
    );
    let leftovers: Vec<String> = std::fs::read_dir(profile.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with("provider-evidence-job-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "both attempt scratch files must be cleaned: {leftovers:?}"
    );
}

#[test]
fn discovery_merge_preserves_unrelated_live_catalogue_edits() {
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let gate = TestGate::new();
    let mut slow = FixtureMode::stream_with_usage();
    slow.gate = Some(gate.clone());
    let server = FixtureServer::start(slow);
    let mut model = generic_fixture_model(&server, profile.path(), workspace.path(), false);
    assert!(model.start_provider_discovery("fixture").is_ok());
    assert!(wait_until(Duration::from_secs(2), || {
        server.state.request_count() >= 1
    }));
    edit_live(&mut model, |catalogue| {
        catalogue.connections.push(ProviderConnection {
            id: "unrelated".into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: "http://127.0.0.1:9/v1".into(),
            ..ProviderConnection::default()
        });
        catalogue.models.push(ModelProfile {
            id: "unrelated:kept".into(),
            connection_id: "unrelated".into(),
            model_id: "kept".into(),
            enabled: true,
            capabilities: [rc_core::model_catalog::Capability::Text]
                .into_iter()
                .collect(),
            ..ModelProfile::default()
        });
    });
    gate.release();
    assert!(wait_until(Duration::from_secs(3), || {
        let changed = model.poll_provider_discovery();
        changed
            && model
                .provider_discovery_view("fixture")
                .is_some_and(|view| view.state == ProviderDiscoveryState::Finished)
    }));
    let catalogue = &model.settings.agent.model_catalog;
    assert!(
        catalogue
            .connections
            .iter()
            .any(|connection| connection.id == "unrelated"),
        "unrelated connection edit must survive the listing merge"
    );
    assert!(
        catalogue
            .models
            .iter()
            .any(|profile| profile.id == "unrelated:kept"),
        "unrelated model edit must survive the listing merge"
    );
    assert!(
        catalogue
            .models
            .iter()
            .any(|profile| profile.model_id == "other"),
        "the validated listing is merged into the current catalogue"
    );
}

#[test]
fn resources_status_cli_labels_its_process_local_scope_boundary() {
    let profile = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rcommander"))
        .args(["resources", "status", "--json"])
        .env("RCOMMANDER_CONFIG_DIR", profile.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["reservation_scope"], "process_local");
    assert_eq!(value["cross_process_reservations_visible"], false);
    assert_eq!(value["active_reservations"], 0);
    assert!(
        value["scope_note"]
            .as_str()
            .is_some_and(|note| note.contains("another application process")),
        "scope note must explain the cross-process boundary: {value}"
    );
}

#[test]
fn credential_binding_change_mid_list_discards_the_listing() {
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let gate = TestGate::new();
    let mut slow = FixtureMode::stream_with_usage();
    slow.gate = Some(gate.clone());
    let server = FixtureServer::start(slow);
    let mut model = generic_fixture_model(&server, profile.path(), workspace.path(), false);
    let before = model.settings.agent.model_catalog.models.len();
    assert!(model.start_provider_discovery("fixture").is_ok());
    assert!(wait_until(Duration::from_secs(2), || {
        server.state.request_count() >= 1
    }));
    model.invalidate_provider_key_statuses();
    gate.release();
    assert!(wait_until(Duration::from_secs(2), || {
        let changed = model.poll_provider_discovery();
        changed
            && model
                .provider_discovery_view("fixture")
                .is_some_and(|view| view.state == ProviderDiscoveryState::Stale)
    }));
    assert_eq!(model.settings.agent.model_catalog.models.len(), before);
}

#[test]
fn waiting_verification_expires_without_dispatch_when_capacity_returns_later() {
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let server = FixtureServer::start(FixtureMode::stream_with_usage());
    let mut model = local_strata_fixture_model(
        &server,
        profile.path(),
        workspace.path(),
        Some(512 * 1024 * 1024),
        3 * GIB,
    );
    let competitor = competitor_reservation(&model, 2 * GIB);
    model
        .start_provider_verification(
            "fixture",
            Some(MODEL),
            VerificationScope::bounded_generation(false),
            false,
        )
        .unwrap();
    model.wait_provider_verification().unwrap();
    model.resource_clock_override = Some(1_000 + 121);
    assert!(model.poll_provider_verification());
    assert_eq!(
        model.provider_verification_view().unwrap().state,
        ProviderVerificationState::TimedOut
    );
    {
        let mut coordinator = model.resource_coordinator.lock().unwrap();
        coordinator.release(competitor, 1_122);
    }
    model.resource_clock_override = Some(1_130);
    assert!(!model.poll_provider_verification());
    assert_eq!(inference_chat_requests(&server), 0);
    assert_eq!(active_reservations(&model), 0);
}
