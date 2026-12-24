//! Opt-in real small-GGUF integration test (owner consent required).
//!
//! Run only with a reviewed small model and explicit approval:
//!   RC_ALLOW_MODEL_DOWNLOAD=1 \
//!   RC_REAL_MODEL_REPO=HuggingFaceTB/SmolLM2-360M-Instruct-GGUF \
//!   RC_REAL_MODEL_FILE=smollm2-360m-instruct-q4_k_m.gguf \
//!   RC_REAL_MODEL_LICENSE=apache-2.0 \
//!   cargo test -p rcommander --test real_model_opt_in -- --ignored --nocapture
//! Optional: RC_REAL_MODEL_TOKEN (gated), RC_REAL_LLAMA_SERVER, RC_REAL_GPU=1.
//! No test in the default suite downloads a model or needs the network.

use rc_core::network::ProxySettings;
use rc_core::policy::Policy;
use rc_huggingface::download::{
    DownloadProgress, NetworkScope, ReceiptFile, ReviewReceipt, download_receipt,
};
use rc_huggingface::gguf::{RuntimeKind, detect_variants, inspect_gguf_file};
use rc_huggingface::hub::HubClient;
use rc_huggingface::library::{LocalStorageConfig, STAGING_DIR};
use rc_huggingface::register::{BINDING_STORE_VERSION, BindingStore, RuntimeBinding};
use rc_llm::StreamControl;
use rc_network::dns::SystemResolver;
use rc_network::egress::EgressBroker;
use rc_runtime::llama_cpp::{GpuSelection, LlamaCppConfig, LlamaServer, probe_llama_cpp};
use rcommander::model::hf_transport::{
    BrokerDownloadTransport, BrokerHubTransport, DownloadTransportConfig, TRUSTED_DOWNLOAD_ORIGINS,
    ensure_hub_grant,
};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn required_env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set for the opt-in test"))
}

fn broker() -> Arc<EgressBroker> {
    Arc::new(EgressBroker::new(
        Arc::new(Policy::restrictive()),
        Arc::new(SystemResolver),
    ))
}

#[test]
#[ignore = "requires explicit owner consent via RC_ALLOW_MODEL_DOWNLOAD=1 and a small reviewed GGUF"]
fn real_small_gguf_cpu_stream_cancel_reload_and_optional_gpu() {
    assert_eq!(
        std::env::var("RC_ALLOW_MODEL_DOWNLOAD").ok().as_deref(),
        Some("1"),
        "explicit owner consent RC_ALLOW_MODEL_DOWNLOAD=1 is required"
    );
    let repo = required_env("RC_REAL_MODEL_REPO");
    let file = required_env("RC_REAL_MODEL_FILE");
    let expected_license = required_env("RC_REAL_MODEL_LICENSE").to_ascii_lowercase();
    let expected_commit = std::env::var("RC_REAL_MODEL_COMMIT").ok();
    let token = std::env::var("RC_REAL_MODEL_TOKEN")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let program = std::env::var("RC_REAL_LLAMA_SERVER")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            let home = rc_core::drive::home_dir().expect("home directory");
            home.join(".unsloth/llama.cpp/build/bin/llama-server")
        });
    assert!(
        program.is_file(),
        "llama-server program not found at {}",
        program.display()
    );

    // Isolated test profile and storage: every artefact lives in this temp dir.
    let profile = tempfile::tempdir().unwrap();
    let library_root = profile.path().join("models");
    std::fs::create_dir_all(&library_root).unwrap();
    let storage_path = profile.path().join("hf_storage.json");
    let mut storage = LocalStorageConfig::default();
    storage.attach("opt-in", &library_root, None, true).unwrap();
    storage.save(&storage_path).unwrap();
    let library = &storage.libraries[0];

    // Origin, revision, license and integrity metadata from the Hub.
    let egress = broker();
    ensure_hub_grant(&egress).unwrap();
    let mut hub = HubClient::new(BrokerHubTransport::with_control(
        egress.clone(),
        ProxySettings::default(),
        StreamControl::default(),
    ));
    let info = hub
        .model_info(&repo, "main", token.as_deref())
        .expect("Hub model info");
    assert!(!info.private, "the opt-in model must be public");
    let license = info
        .license
        .clone()
        .unwrap_or_default()
        .to_ascii_lowercase();
    assert!(
        license.contains(&expected_license),
        "license mismatch: repo reports {license:?}, expected {expected_license:?}"
    );
    assert!(info.sha.len() >= 7, "Hub must report a commit revision");
    if let Some(expected) = &expected_commit {
        assert_eq!(
            &info.sha, expected,
            "revision must match the reviewed commit"
        );
    }
    let (variants, incomplete) = detect_variants(&info.files);
    assert!(
        incomplete.is_empty(),
        "review must not have incomplete shards"
    );
    let variant = variants
        .iter()
        .find(|variant| {
            variant
                .shards
                .iter()
                .any(|shard| shard.path.ends_with(&file))
        })
        .expect("reviewed GGUF file must exist in the repo");
    assert_eq!(
        variant.shards.len(),
        1,
        "opt-in starter must be a single-file GGUF"
    );
    let shard = &variant.shards[0];
    assert!(
        shard
            .lfs_sha256
            .as_deref()
            .or(shard.oid.as_deref())
            .is_some(),
        "integrity digest must be present before download"
    );

    let files = vec![ReceiptFile {
        path: shard.path.clone(),
        size: shard.size.max(shard.lfs_size.unwrap_or(0)),
        sha256: shard.lfs_sha256.clone(),
    }];
    let required: u64 = files.iter().map(|f| f.size).sum();
    let receipt = ReviewReceipt {
        version: 1,
        receipt_id: "optin-real-model".into(),
        owner: "owner-opt-in".into(),
        operation: "optin-real-model".into(),
        repo_id: info.id.clone(),
        commit: info.sha.clone(),
        variant: variant.name.clone(),
        files,
        license: Some(license.clone()),
        license_acknowledged: true,
        library_id: library.library_id.clone(),
        destination_root: library_root.to_string_lossy().to_string(),
        required_bytes: required,
        expected_free_after: None,
        network: NetworkScope {
            origins: TRUSTED_DOWNLOAD_ORIGINS
                .iter()
                .map(|o| o.to_string())
                .collect(),
            max_bytes: required + 16 * 1024 * 1024,
            purpose: "owner-approved opt-in real model test".into(),
        },
        created_at: 0,
        result: None,
    };
    let mut transport = BrokerDownloadTransport::for_receipt(
        egress.clone(),
        &receipt,
        ProxySettings::default(),
        token.clone(),
        DownloadTransportConfig::default(),
    )
    .expect("download grant");
    let urls = vec![(
        format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            info.id, info.sha, shard.path
        ),
        None,
    )];
    let mut receipt = receipt;
    let mut progress_events = 0usize;
    let result = download_receipt(
        &mut transport,
        &mut receipt,
        &library_root,
        &library_root.join(STAGING_DIR),
        &urls,
        &StreamControl::default(),
        &mut |progress: DownloadProgress| {
            if progress.total_done > 0 {
                progress_events += 1;
            }
        },
    )
    .expect("verified download");
    assert!(result.verified && result.published);
    assert!(progress_events > 0);
    let model_path = library_root.join(&shard.path);
    let meta = inspect_gguf_file(&model_path).expect("real GGUF header");
    assert!(meta.tensor_count > 0, "a real model has tensors");

    // Register into an isolated binding store.
    let store_path = profile.path().join("model-bindings.json");
    let binding = RuntimeBinding {
        version: BINDING_STORE_VERSION,
        id: "hfb-optin".into(),
        owner: "owner-opt-in".into(),
        repo_id: info.id.clone(),
        commit: info.sha.clone(),
        variant: variant.name.clone(),
        library_id: library.library_id.clone(),
        runtime: RuntimeKind::LlamaCpp,
        registered_model: "optin-model".into(),
        relative_files: vec![shard.path.clone()],
        projector: None,
        copy_required: false,
        created_at: 0,
        last_test: None,
        last_benchmark: None,
        removed_at: None,
    };
    let mut store = BindingStore::default();
    store.upsert(binding).unwrap();
    store.save(&store_path).unwrap();

    let capabilities = probe_llama_cpp(&program, Duration::from_secs(15)).expect("runtime probe");
    // CPU inference with streaming and measured tokens.
    let mut config = LlamaCppConfig::new(program.clone(), model_path.clone(), "optin-cpu");
    config.gpu = GpuSelection::CpuOnly;
    config.context_tokens = 2048;
    config.threads = Some(2);
    config.startup_timeout = Duration::from_secs(180);
    config.request_timeout = Duration::from_secs(180);
    let log = profile.path().join("cpu.log");
    let mut cpu = LlamaServer::launch(&config, &capabilities, &log, &StreamControl::default())
        .expect("CPU server launch");
    assert!(cpu.health());
    let mut streamed = String::new();
    let reply = cpu
        .chat_stream("Say hello.", 24, &StreamControl::default(), &mut |chunk| {
            streamed.push_str(chunk)
        })
        .expect("CPU inference");
    assert!(!reply.text.trim().is_empty(), "real model must answer");
    assert!(
        reply.answer_tokens.unwrap_or(0) > 0,
        "runtime must report token usage"
    );
    let started = Instant::now();
    let _ = started;
    let cancelled = {
        let control = StreamControl::default();
        control.cancel();
        cpu.chat_stream("Write a long paragraph.", 128, &control, &mut |_| {})
    };
    assert!(matches!(
        cancelled,
        Err(_)
            | Ok(rc_runtime::llama_cpp::LlamaReply {
                cancelled: true,
                ..
            })
    ));
    let cpu_port = cpu.port;
    cpu.unload().unwrap();
    assert!(
        !cpu_health(cpu_port),
        "unload must release the loopback port"
    );
    // Reload after unload.
    let mut reloaded = LlamaServer::launch(&config, &capabilities, &log, &StreamControl::default())
        .expect("reload after unload");
    assert!(reloaded.health());
    let reply = reloaded
        .chat_stream("Hello again.", 16, &StreamControl::default(), &mut |_| {})
        .unwrap();
    assert!(!reply.text.trim().is_empty());

    // Optional real GPU verification: claim only after a real completion.
    if std::env::var("RC_REAL_GPU").ok().as_deref() == Some("1") {
        let has_gpu = !capabilities.devices.is_empty();
        if has_gpu {
            let mut gpu_config = config.clone();
            gpu_config.alias = "optin-gpu".into();
            gpu_config.gpu = GpuSelection::Auto;
            let mut gpu = LlamaServer::launch(
                &gpu_config,
                &capabilities,
                &profile.path().join("gpu.log"),
                &StreamControl::default(),
            )
            .expect("GPU launch");
            let reply = gpu
                .chat_stream("Say GPU.", 16, &StreamControl::default(), &mut |_| {})
                .expect("GPU inference");
            assert!(!reply.text.trim().is_empty());
            assert!(
                gpu.inference_verified_backend.is_some() || gpu.gpu_requested.is_none(),
                "GPU backend must be declared only after a real completion returns tokens"
            );
            gpu.unload().unwrap();
        } else {
            eprintln!("RC_REAL_GPU=1 but no GPU device was reported; CPU fallback is expected");
            assert!(capabilities.cpu_fallback);
        }
    } else if capabilities.devices.is_empty() {
        // Explicit honest fallback when no GPU is available.
        assert!(capabilities.cpu_fallback);
    }
    reloaded.unload().unwrap();
    drop(profile);
}

fn cpu_health(port: u16) -> bool {
    use std::io::{Read, Write};
    let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    if stream
        .write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut buffer = [0u8; 64];
    stream.read(&mut buffer).map(|n| n > 0).unwrap_or(false)
}
