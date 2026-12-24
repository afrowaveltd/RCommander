#![cfg(test)]
//! Priority 6 end-to-end automated scenario over a local loopback recording
//! Hub, from search to a verified local prompt, plus failure paths.

use super::Model;
use crate::model::hf_download::HfFixture;
use crate::model::hf_register::HfRegisterBackend;
use rc_core::config::Settings;
use rc_core::location::Location;
use rc_huggingface::download::{DownloadState, RecoveryState};
use rc_huggingface::gguf::{HardwareEvidence, RuntimeEvidence, RuntimeKind};
use rc_huggingface::library::read_descriptor;
use rc_huggingface::register::{BenchmarkSample, LocalPromptReply, LocalPromptRequest};
use rc_network::egress::{OriginScope, Scheme};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn gguf_content(len: usize) -> Vec<u8> {
    let mut bytes = b"GGUF".to_vec();
    bytes.extend(3u32.to_le_bytes());
    bytes.extend(2u64.to_le_bytes());
    bytes.extend(2u64.to_le_bytes());
    for (key, value) in [
        ("general.architecture", "gemma3"),
        ("general.name", "Fixture"),
    ] {
        bytes.extend((key.len() as u64).to_le_bytes());
        bytes.extend(key.as_bytes());
        bytes.extend(8u32.to_le_bytes());
        bytes.extend((value.len() as u64).to_le_bytes());
        bytes.extend(value.as_bytes());
    }
    let mut counter = 0u32;
    while bytes.len() < len {
        counter = counter.wrapping_mul(1664525).wrapping_add(1013904223);
        bytes.extend(counter.to_le_bytes());
    }
    bytes.truncate(len);
    bytes
}

struct HubFixtureServer {
    port: u16,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl HubFixtureServer {
    fn spawn(
        content: Vec<u8>,
        serve_content: Vec<u8>,
        delay_per_chunk: Duration,
        chunk: usize,
    ) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let served_sha_thread = hex(&Sha256::digest(&content));
        let content_len = content.len();
        let handle = std::thread::spawn(move || {
            while !stop_thread.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let content = serve_content.clone();
                        let served_sha = served_sha_thread.clone();
                        std::thread::spawn(move || {
                            serve_hub_connection(
                                stream,
                                &content,
                                &served_sha,
                                content_len,
                                delay_per_chunk,
                                chunk,
                            );
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            stop,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn fixture(&self) -> HfFixture {
        HfFixture {
            base_url: self.base_url(),
            origins: vec![OriginScope::new(Scheme::Http, "127.0.0.1", self.port, "").unwrap()],
        }
    }
}

impl Drop for HubFixtureServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve_hub_connection(
    mut stream: TcpStream,
    content: &[u8],
    served_sha: &str,
    metadata_len: usize,
    delay_per_chunk: Duration,
    chunk: usize,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let mut request = Vec::new();
    let mut buffer = [0u8; 1024];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") && request.len() < 32 * 1024 {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => request.extend_from_slice(&buffer[..read]),
        }
    }
    let text = String::from_utf8_lossy(&request);
    let first_line = text.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let _method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut range_start: Option<u64> = None;
    for line in text.lines().skip(1) {
        let lower = line.to_ascii_lowercase();
        if let Some(value) = lower.strip_prefix("range:")
            && let Some(value) = value.trim().strip_prefix("bytes=")
        {
            let start = value.split('-').next().unwrap_or("");
            range_start = start.parse().ok();
        }
    }
    let respond = |stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]| {
        let head = format!(
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nETag: \"etag-1\"\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body);
        let _ = stream.shutdown(std::net::Shutdown::Write);
    };
    let search_json = "[{\"id\":\"org/fixture-model\",\"pipeline_tag\":\"text-generation\",\"library_name\":\"gguf\",\"tags\":[\"gguf\"],\"downloads\":10,\"likes\":1,\"private\":false,\"gated\":false}]".to_string();
    let info_json = format!(
        "{{\"id\":\"org/fixture-model\",\"sha\":\"{COMMIT}\",\"private\":false,\"gated\":false,\"pipeline_tag\":\"text-generation\",\"library_name\":\"gguf\",\"tags\":[\"gguf\"],\"downloads\":10,\"likes\":1,\"cardData\":{{\"license\":\"apache-2.0\"}},\"siblings\":[{{\"rfilename\":\"model-Q8_0.gguf\",\"size\":{metadata_len},\"lfs\":{{\"oid\":\"sha256:{served_sha}\",\"size\":{metadata_len}}}}}]}}"
    );
    let tree_json = format!(
        "[{{\"type\":\"file\",\"path\":\"model-Q8_0.gguf\",\"size\":{metadata_len},\"lfs\":{{\"oid\":\"sha256:{served_sha}\",\"size\":{metadata_len}}}}}]"
    );
    if path == "/api/models" {
        let _ = query;
        respond(
            &mut stream,
            "200 OK",
            "application/json",
            search_json.as_bytes(),
        );
        return;
    }
    if path == "/api/models/org/fixture-model" {
        respond(
            &mut stream,
            "200 OK",
            "application/json",
            info_json.as_bytes(),
        );
        return;
    }
    if path == format!("/api/models/org/fixture-model/tree/{COMMIT}") {
        respond(
            &mut stream,
            "200 OK",
            "application/json",
            tree_json.as_bytes(),
        );
        return;
    }
    if path.starts_with("/org/fixture-model/raw/") {
        respond(
            &mut stream,
            "200 OK",
            "text/plain; charset=utf-8",
            b"# Fixture model\n\nLicense: apache-2.0\n\nThis is untrusted card text.",
        );
        return;
    }
    if path == format!("/org/fixture-model/resolve/{COMMIT}/model-Q8_0.gguf") {
        let total = content.len();
        let start = range_start.unwrap_or(0) as usize;
        if start >= total {
            respond(
                &mut stream,
                "416 Range Not Satisfiable",
                "text/plain",
                b"bad range",
            );
            return;
        }
        let body = &content[start..];
        let status = if start > 0 {
            "206 Partial Content"
        } else {
            "200 OK"
        };
        let range_header = if start > 0 {
            format!("Content-Range: bytes {start}-{}/{total}\r\n", total - 1)
        } else {
            String::new()
        };
        let head = format!(
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nETag: \"etag-1\"\r\n{range_header}\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        for piece in body.chunks(chunk.max(1)) {
            if stream.write_all(piece).is_err() {
                return;
            }
            if !delay_per_chunk.is_zero() {
                std::thread::sleep(delay_per_chunk);
            }
        }
        let _ = stream.shutdown(std::net::Shutdown::Write);
        return;
    }
    respond(&mut stream, "404 Not Found", "text/plain", b"not found");
}

struct ScenarioBackend {
    prompts: Mutex<Vec<LocalPromptRequest>>,
    registrations: AtomicUsize,
}

impl ScenarioBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            prompts: Mutex::new(Vec::new()),
            registrations: AtomicUsize::new(0),
        })
    }
}

impl HfRegisterBackend for ScenarioBackend {
    fn register_ollama(
        &self,
        _model_name: &str,
        _first_shard: &Path,
        _work_dir: &Path,
    ) -> Result<(), String> {
        self.registrations.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
    fn unregister_ollama(&self, _model_name: &str) -> Result<(), String> {
        Ok(())
    }
    fn prompt(&self, request: &LocalPromptRequest) -> Result<LocalPromptReply, String> {
        self.prompts.lock().unwrap().push(request.clone());
        Ok(LocalPromptReply {
            runtime: request.runtime,
            model: request.registered_model.clone(),
            text: format!("fixture reply: {}", request.prompt),
        })
    }
    fn benchmark(&self, request: &LocalPromptRequest) -> Result<BenchmarkSample, String> {
        self.prompts.lock().unwrap().push(request.clone());
        Ok(BenchmarkSample {
            prompt_tokens: Some(6),
            answer_tokens: Some(9),
            elapsed_ms: 300,
        })
    }
    fn llama_cpp_program(&self) -> Option<PathBuf> {
        Some(PathBuf::from("/usr/bin/llama-server"))
    }
}

fn app(config: &Path, home: &Path) -> Model {
    let mut model = Model::for_test(
        Settings::default(),
        Location::local(home),
        Location::local(home),
    );
    model.config_dir_override = Some(config.to_path_buf());
    model
}

fn wait_browser(model: &mut Model, timeout: Duration, predicate: impl Fn(&Model) -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        model.poll_hf_browser();
        if predicate(model) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_download(model: &mut Model, timeout: Duration, predicate: impl Fn(&Model) -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        model.poll_hf_download();
        if predicate(model) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_register(model: &mut Model, timeout: Duration, predicate: impl Fn(&Model) -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        model.poll_hf_register();
        if predicate(model) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn set_runtime_fixture(model: &mut Model, backend: Arc<ScenarioBackend>) {
    model.hf_runtime_evidence = Some(vec![
        RuntimeEvidence {
            kind: RuntimeKind::LlamaCpp,
            present: true,
            version: None,
            can_register_gguf: true,
            copies_bytes: false,
            detail: None,
        },
        RuntimeEvidence {
            kind: RuntimeKind::Ollama,
            present: true,
            version: Some("0.40.25".into()),
            can_register_gguf: true,
            copies_bytes: true,
            detail: None,
        },
    ]);
    model.hf_register_hardware = Some(HardwareEvidence {
        ram_available: Some(8 * 1024 * 1024 * 1024),
        ram_total: Some(16 * 1024 * 1024 * 1024),
        vram_available: Some(4 * 1024 * 1024 * 1024),
        vram_total: Some(8 * 1024 * 1024 * 1024),
    });
    model.hf_register_backend_override = Some(backend);
}

#[test]
fn full_hugging_face_journey_search_download_restart_resume_register_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("cfg");
    let content = gguf_content(512 * 1024);
    let hub = HubFixtureServer::spawn(
        content.clone(),
        content.clone(),
        Duration::from_millis(3),
        8 * 1024,
    );
    let backend = ScenarioBackend::new();

    // 1-5: search, open detail, variant, storage, licence approval.
    let mut model = app(&config, dir.path());
    model.hf_storage_create_default().unwrap();
    model.hf_storage_refresh();
    model.hf_fixture = Some(hub.fixture());
    model.open_hf_browser();
    model.hf_browser.query = "fixture".into();
    model.hf_search(None, true).unwrap();
    assert!(wait_browser(&mut model, Duration::from_secs(5), |model| {
        !model.hf_browser.busy
            && model
                .hf_browser
                .page
                .as_ref()
                .is_some_and(|page| !page.models.is_empty())
    }));
    assert_eq!(
        model.hf_browser.page.as_ref().unwrap().models[0].id,
        "org/fixture-model"
    );
    model.hf_open_repo("org/fixture-model").unwrap();
    let detail_ok = wait_browser(&mut model, Duration::from_secs(5), |model| {
        !model.hf_browser.busy
            && model.hf_browser.info.is_some()
            && !model.hf_browser.variants.is_empty()
    });
    assert!(
        detail_ok,
        "busy={} error={:?} info={} variants={}",
        model.hf_browser.busy,
        model.hf_browser.error,
        model.hf_browser.info.is_some(),
        model.hf_browser.variants.len()
    );
    assert_eq!(model.hf_browser.variants.len(), 1);
    assert_eq!(
        model.hf_browser.variants[0].quantization.as_deref(),
        Some("Q8_0")
    );
    model.hf_browser.selected_variant = Some(0);
    model.hf_browser.selected_target = Some("default".into());
    model.hf_browser.terms_accepted = true;
    model.hf_download.review = None;
    let review = model.hf_review_download().unwrap();
    assert!(review.blocker.is_none(), "{review:?}");
    assert_eq!(review.license.as_deref(), Some("apache-2.0"));

    // 6: start download; 7: interrupt and simulate an application restart.
    model.hf_download_start().unwrap();
    assert!(wait_download(&mut model, Duration::from_secs(5), |model| {
        model
            .hf_download
            .job
            .as_ref()
            .is_some_and(|job| job.transferred > 0 && job.state == DownloadState::Downloading)
    }));
    assert!(model.hf_download_pause());
    assert!(wait_download(&mut model, Duration::from_secs(5), |model| {
        !model.hf_download_running()
            && model
                .hf_download
                .job
                .as_ref()
                .is_some_and(|job| job.state == DownloadState::Paused)
    }));
    drop(model);

    // 8-10: restart, recovery scan, resume, integrity verification, publication.
    let mut restarted = app(&config, dir.path());
    restarted.hf_storage_refresh();
    restarted.hf_fixture = Some(hub.fixture());
    restarted.hf_download_scan();
    assert!(wait_download(
        &mut restarted,
        Duration::from_secs(5),
        |model| { !model.hf_download.scanning && !model.hf_download.recovered.is_empty() }
    ));
    assert_eq!(
        restarted.hf_download.recovered[0].recovery,
        RecoveryState::Resumable
    );
    let receipt_id = restarted.hf_download.recovered[0].receipt_id.clone();
    restarted.hf_download_resume_recovered(&receipt_id).unwrap();
    let resumed = wait_download(&mut restarted, Duration::from_secs(10), |model| {
        !model.hf_download_running()
            && model
                .hf_download
                .job
                .as_ref()
                .is_some_and(|job| job.state == DownloadState::Completed && job.published)
    });
    assert!(
        resumed,
        "state={:?} detail={:?} error={:?} recovered={:?}",
        restarted.hf_download.job.as_ref().map(|job| job.state),
        restarted
            .hf_download
            .job
            .as_ref()
            .and_then(|job| job.detail.clone()),
        restarted.hf_download.error,
        restarted.hf_download.recovered
    );
    let job = restarted.hf_download.job.clone().unwrap();
    assert!(job.verified && job.published);
    let root = job.library_root.clone();
    let published = job.completed_path.clone().unwrap();
    assert_eq!(std::fs::read(&published).unwrap(), content);
    let descriptor = read_descriptor(&root).unwrap();
    assert!(
        descriptor.models.iter().any(|entry| entry
            .files
            .iter()
            .any(|file| file.path == "model-Q8_0.gguf")),
        "descriptor: {descriptor:?}"
    );

    // 11: register in the local runtime and catalogue.
    set_runtime_fixture(&mut restarted, Arc::clone(&backend));
    restarted.hf_register_probe().unwrap();
    assert!(wait_register(
        &mut restarted,
        Duration::from_secs(5),
        |model| { !model.hf_register.probing && !model.hf_register.evidence.is_empty() }
    ));
    restarted.hf_register_select_runtime(RuntimeKind::Ollama);
    restarted.hf_register.model_name = "hf-fixture-q8".into();
    let preview = restarted.hf_register_preview().unwrap();
    assert!(preview.can_register, "{preview:?}");
    restarted.hf_register_apply().unwrap();
    assert!(wait_register(
        &mut restarted,
        Duration::from_secs(5),
        |model| { !model.hf_register.busy && !model.hf_register.bindings.is_empty() }
    ));
    let binding = restarted.hf_register.bindings[0].clone();
    assert_eq!(backend.registrations.load(Ordering::Acquire), 1);
    assert!(
        restarted
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .any(|entry| entry.id == binding.id && entry.enabled && entry.local)
    );

    // 12: local test prompt through the recording backend.
    restarted.hf_register.prompt_input = "Say hello to the library".into();
    restarted.hf_register_test_prompt(&binding.id).unwrap();
    assert!(wait_register(
        &mut restarted,
        Duration::from_secs(5),
        |model| { !model.hf_register.busy && model.hf_register.prompt_reply.is_some() }
    ));
    assert_eq!(
        restarted.hf_register.prompt_reply.as_deref(),
        Some("fixture reply: Say hello to the library")
    );
    let stored =
        rc_huggingface::register::BindingStore::load(&restarted.hf_register_bindings_path())
            .unwrap();
    let stored_binding = stored.active(&binding.id).unwrap();
    assert!(
        stored_binding
            .last_test
            .as_ref()
            .is_some_and(|test| test.ok)
    );
    // The verified model file is untouched after the whole journey.
    assert_eq!(std::fs::read(&published).unwrap(), content);
}

#[test]
fn corrupted_content_is_rejected_without_publishing_or_mutating_the_descriptor() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("cfg");
    let content = gguf_content(64 * 1024);
    let mut wrong = content.clone();
    let tail = wrong.len() - 1;
    wrong[tail] ^= 0xff;
    let hub = HubFixtureServer::spawn(content.clone(), wrong, Duration::ZERO, 16 * 1024);
    let mut model = app(&config, dir.path());
    model.hf_storage_create_default().unwrap();
    model.hf_storage_refresh();
    model.hf_fixture = Some(hub.fixture());
    model.hf_browser.info = Some(rc_huggingface::hub::ModelInfo {
        id: "org/fixture-model".into(),
        sha: COMMIT.into(),
        private: false,
        gated: false,
        pipeline_tag: Some("text-generation".into()),
        library_name: Some("gguf".into()),
        tags: vec![],
        downloads: 1,
        likes: 0,
        last_modified: None,
        license: Some("apache-2.0".into()),
        base_model: None,
        files: vec![rc_huggingface::hub::FileEntry {
            path: "model-Q8_0.gguf".into(),
            size: content.len() as u64,
            oid: None,
            lfs_sha256: Some(format!("sha256:{}", hex(&Sha256::digest(&content)))),
            lfs_size: Some(content.len() as u64),
        }],
    });
    model.hf_browser.variants = vec![rc_huggingface::gguf::GgufVariant {
        name: "model-Q8_0.gguf".into(),
        quantization: Some("Q8_0".into()),
        shards: vec![model.hf_browser.info.as_ref().unwrap().files[0].clone()],
        projector: None,
        total_bytes: content.len() as u64,
    }];
    model.hf_browser.selected_variant = Some(0);
    model.hf_browser.selected_target = Some("default".into());
    model.hf_browser.terms_accepted = true;
    model.hf_download.review = None;
    model.hf_download_start().unwrap();
    assert!(wait_download(&mut model, Duration::from_secs(5), |model| {
        !model.hf_download_running()
            && model
                .hf_download
                .job
                .as_ref()
                .is_some_and(|job| matches!(job.state, DownloadState::Failed))
    }));
    let root = config.join("models");
    assert!(!root.join("model-Q8_0.gguf").exists());
    let descriptor = read_descriptor(&root).unwrap();
    assert!(descriptor.models.is_empty());
    let staging = root.join(rc_huggingface::library::STAGING_DIR);
    assert!(!staging.join("model-Q8_0.rc-part").exists());
}

fn select_fixture_download(model: &mut Model, content: &[u8]) {
    let file = rc_huggingface::hub::FileEntry {
        path: "model-Q8_0.gguf".into(),
        size: content.len() as u64,
        oid: None,
        lfs_sha256: Some(format!("sha256:{}", hex(&Sha256::digest(content)))),
        lfs_size: Some(content.len() as u64),
    };
    model.hf_browser.info = Some(rc_huggingface::hub::ModelInfo {
        id: "org/fixture-model".into(),
        sha: COMMIT.into(),
        private: false,
        gated: false,
        pipeline_tag: Some("text-generation".into()),
        library_name: Some("gguf".into()),
        tags: vec![],
        downloads: 1,
        likes: 0,
        last_modified: None,
        license: Some("apache-2.0".into()),
        base_model: None,
        files: vec![file.clone()],
    });
    model.hf_browser.variants = vec![rc_huggingface::gguf::GgufVariant {
        name: "model-Q8_0.gguf".into(),
        quantization: Some("Q8_0".into()),
        shards: vec![file],
        projector: None,
        total_bytes: content.len() as u64,
    }];
    model.hf_browser.selected_variant = Some(0);
    model.hf_browser.selected_target = Some("default".into());
    model.hf_browser.terms_accepted = true;
    model.hf_download.review = None;
}

fn pause_partial_download(
    config: &Path,
    home: &Path,
    hub: &HubFixtureServer,
    content: &[u8],
) -> PathBuf {
    let mut model = app(config, home);
    model.hf_storage_create_default().unwrap();
    model.hf_storage_refresh();
    model.hf_fixture = Some(hub.fixture());
    select_fixture_download(&mut model, content);
    model.hf_download_start().unwrap();
    assert!(wait_download(&mut model, Duration::from_secs(5), |model| {
        model
            .hf_download
            .job
            .as_ref()
            .is_some_and(|job| job.transferred > 0 && job.state == DownloadState::Downloading)
    }));
    assert!(model.hf_download_pause());
    assert!(wait_download(&mut model, Duration::from_secs(5), |model| {
        !model.hf_download_running()
            && model
                .hf_download
                .job
                .as_ref()
                .is_some_and(|job| job.state == DownloadState::Paused)
    }));
    config.join("models")
}

#[test]
fn disconnected_disk_reports_unavailable_then_resumes_when_restored() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("cfg");
    let content = gguf_content(512 * 1024);
    let hub = HubFixtureServer::spawn(
        content.clone(),
        content.clone(),
        Duration::from_millis(3),
        8 * 1024,
    );
    let root = pause_partial_download(&config, dir.path(), &hub, &content);
    let detached = config.join("models-detached");
    std::fs::rename(&root, &detached).unwrap();
    let mut model = app(&config, dir.path());
    model.hf_fixture = Some(hub.fixture());
    model.hf_storage_refresh();
    let view = model
        .hf_storage
        .views
        .iter()
        .find(|view| view.name == "default")
        .unwrap();
    assert!(
        !view.available,
        "detached root must be reported unavailable"
    );
    model.hf_download_scan();
    assert!(wait_download(&mut model, Duration::from_secs(5), |model| {
        !model.hf_download.scanning
    }));
    assert!(
        model.hf_download.recovered.is_empty(),
        "an unavailable library cannot be resumed"
    );
    std::fs::rename(&detached, &root).unwrap();
    model.hf_storage_refresh();
    assert!(
        model
            .hf_storage
            .views
            .iter()
            .any(|view| view.name == "default" && view.available)
    );
    model.hf_download_scan();
    assert!(wait_download(&mut model, Duration::from_secs(5), |model| {
        !model.hf_download.scanning && !model.hf_download.recovered.is_empty()
    }));
    assert_eq!(
        model.hf_download.recovered[0].recovery,
        RecoveryState::Resumable
    );
    let receipt_id = model.hf_download.recovered[0].receipt_id.clone();
    model.hf_download_resume_recovered(&receipt_id).unwrap();
    assert!(wait_download(
        &mut model,
        Duration::from_secs(10),
        |model| {
            !model.hf_download_running()
                && model
                    .hf_download
                    .job
                    .as_ref()
                    .is_some_and(|job| job.state == DownloadState::Completed && job.published)
        }
    ));
    assert_eq!(
        std::fs::read(root.join("model-Q8_0.gguf")).unwrap(),
        content
    );
}

#[test]
fn library_moved_to_a_new_path_is_reattached_and_resumed_without_rewriting_it() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("cfg");
    let content = gguf_content(512 * 1024);
    let hub = HubFixtureServer::spawn(
        content.clone(),
        content.clone(),
        Duration::from_millis(3),
        8 * 1024,
    );
    let root = pause_partial_download(&config, dir.path(), &hub, &content);
    let moved = config.join("models-moved");
    std::fs::rename(&root, &moved).unwrap();

    let mut model = app(&config, dir.path());
    model.hf_fixture = Some(hub.fixture());
    model.hf_storage_forget("default").unwrap();
    model
        .hf_storage_attach("moved", &moved.to_string_lossy(), false)
        .unwrap();
    model.hf_storage_refresh();
    assert!(
        model
            .hf_storage
            .views
            .iter()
            .any(|view| view.name == "moved" && view.available && view.default)
    );
    model.hf_download_scan();
    assert!(wait_download(&mut model, Duration::from_secs(5), |model| {
        !model.hf_download.scanning && !model.hf_download.recovered.is_empty()
    }));
    assert_eq!(
        model.hf_download.recovered[0].recovery,
        RecoveryState::Resumable
    );
    assert_eq!(
        std::fs::canonicalize(&model.hf_download.recovered[0].library_root).unwrap(),
        std::fs::canonicalize(&moved).unwrap()
    );
    let receipt_id = model.hf_download.recovered[0].receipt_id.clone();
    model.hf_download_resume_recovered(&receipt_id).unwrap();
    assert!(wait_download(
        &mut model,
        Duration::from_secs(10),
        |model| {
            !model.hf_download_running()
                && model
                    .hf_download
                    .job
                    .as_ref()
                    .is_some_and(|job| job.state == DownloadState::Completed && job.published)
        }
    ));
    assert_eq!(
        std::fs::read(moved.join("model-Q8_0.gguf")).unwrap(),
        content
    );
    assert!(!root.exists());
    assert!(read_descriptor(&moved).unwrap().models.iter().any(|entry| {
        entry
            .files
            .iter()
            .any(|file| file.path == "model-Q8_0.gguf")
    }));
}
