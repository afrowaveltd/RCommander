//! Isolated real first-run acceptance for the local AI setup (owner-approved
//! SmolLM2-360M Q8_0 and a locally packaged trusted llama.cpp runtime).
//!
//! Run opt-in with existing approved artifacts:
//!   RC_ACCEPTANCE_MODEL_FILE=/path/to/smolm2-360m-instruct-q8_0.gguf \
//!   RC_ACCEPTANCE_RUNTIME_PACKAGE=/path/to/package-dir \
//!   RC_ACCEPTANCE_TRUST_CATALOG=/path/to/trusted-catalog.json \
//!   cargo test --locked -p rcommander --test first_ai_acceptance -- --ignored --nocapture
//!
//! No download of a new model is performed; the existing model file is linked
//! into an isolated clean library (hard link when possible) so the test does
//! not mutate the owner's kept test directory.

use rc_core::network::ProxySettings;
use rc_core::policy::{Operation, Policy};
use rc_huggingface::library::LocalStorageConfig;
use rc_llm::StreamControl;
use rc_network::dns::SystemResolver;
use rc_network::egress::EgressBroker;
use rc_runtime::bootstrap::{
    BootstrapRuntime, ModelCandidate, PlannedChange, SetupMode, SetupProposal, StorageChoice,
};
use rc_runtime::bootstrap_run::{
    BootstrapRun, BootstrapRunBackend, RunOptions, RunOutcome, advance, load_run, rollback,
    save_run,
};
use rc_runtime::llama_cpp::{GpuSelection, LlamaCppConfig, LlamaServer, probe_llama_cpp};
use rc_runtime::runtime_distribution::TrustedRuntimeCatalog;
use rcommander::model::bootstrap_backend::{DesktopBootstrapBackend, host_machine_id};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

fn required_env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set for acceptance"))
}

struct AcceptanceFixture {
    _dir: tempfile::TempDir,
    cfg: PathBuf,
    library_root: PathBuf,
    runtime_package: PathBuf,
    trust_catalog: TrustedRuntimeCatalog,
    model_file_name: String,
}

fn fixture() -> AcceptanceFixture {
    let source_model = PathBuf::from(required_env("RC_ACCEPTANCE_MODEL_FILE"));
    assert!(source_model.is_file(), "approved model file must exist");
    let runtime_package = PathBuf::from(required_env("RC_ACCEPTANCE_RUNTIME_PACKAGE"));
    assert!(runtime_package.is_dir(), "runtime package dir must exist");
    let catalog_text = std::fs::read_to_string(required_env("RC_ACCEPTANCE_TRUST_CATALOG"))
        .expect("trusted catalog readable");
    let trust_catalog = TrustedRuntimeCatalog::parse(&catalog_text).expect("valid catalog");
    let model_file_name = source_model
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("clean-profile");
    std::fs::create_dir_all(&cfg).unwrap();
    let library_root = dir.path().join("existing-library");
    std::fs::create_dir_all(&library_root).unwrap();
    let mut storage = LocalStorageConfig::default();
    storage
        .attach("existing-models", &library_root, None, true)
        .expect("isolated library descriptor");
    storage.default_library = Some("existing-models".into());
    storage.save(&cfg.join("hf_storage.json")).unwrap();
    let linked = library_root.join(&model_file_name);
    if std::fs::hard_link(&source_model, &linked).is_err() {
        std::fs::copy(&source_model, &linked).expect("model copy fallback");
    }
    // The isolated profile must start without any runtime version.
    assert!(!cfg.join("runtimes").exists());
    AcceptanceFixture {
        _dir: dir,
        cfg,
        library_root,
        runtime_package,
        trust_catalog,
        model_file_name,
    }
}

fn broker() -> Arc<EgressBroker> {
    let mut policy = Policy::restrictive();
    policy.approve_for_session(Operation::Network);
    Arc::new(EgressBroker::new(
        Arc::new(policy),
        Arc::new(SystemResolver),
    ))
}

fn make_backend(fixture: &AcceptanceFixture) -> DesktopBootstrapBackend {
    let mut backend = DesktopBootstrapBackend::new(
        "acceptance-owner".into(),
        fixture.cfg.clone(),
        broker(),
        ProxySettings::default(),
        None,
        None,
        StreamControl::default(),
    );
    backend.set_system_runtime_discovery(false);
    backend.set_trusted_runtime_catalog(fixture.trust_catalog.clone());
    backend.set_runtime_package_source(fixture.runtime_package.clone());
    backend
}

fn proposal(fixture: &AcceptanceFixture) -> SetupProposal {
    let model_size = std::fs::metadata(fixture.library_root.join(&fixture.model_file_name))
        .expect("model metadata")
        .len();
    SetupProposal {
        version: rc_runtime::bootstrap::BOOTSTRAP_PROPOSAL_VERSION,
        candidate: ModelCandidate {
            id: "smollm2-360m-q8".into(),
            repo_id: "HuggingFaceTB/SmolLM2-360M-Instruct-GGUF".into(),
            file: fixture.model_file_name.clone(),
            display_name: "SmolLM2 360M Instruct (Q8_0)".into(),
            parameters_millions: 360,
            quantization: "Q8_0".into(),
            size_bytes: model_size,
            context_tokens: 2048,
            license: "Apache-2.0".into(),
            source_url: "https://huggingface.co/HuggingFaceTB/SmolLM2-360M-Instruct-GGUF".into(),
            description_key: "bootstrap.candidate.smollm2".into(),
        },
        runtime: BootstrapRuntime::LlamaCpp,
        runtime_present: false,
        backend: "cpu".into(),
        threads: 2,
        context_tokens: 2048,
        estimated_need_bytes: Some(model_size),
        download_bytes: model_size,
        copy_required: false,
        extra_copy_bytes: 0,
        storage: Some(StorageChoice {
            exact: None,
            mount: fixture.library_root.to_string_lossy().to_string(),
            available_bytes: Some(10 * 1024 * 1024 * 1024),
        }),
        changes: vec![PlannedChange::InstallRuntimePackage {
            package: "llama.cpp".into(),
            version: "trusted-local".into(),
            requires_helper: true,
        }],
        reasons: vec!["bootstrap.reason.small_cpu".into()],
        warnings: vec![],
        requires_approval: true,
    }
}

#[test]
#[ignore = "requires owner-approved existing SmolLM2 Q8_0 and a locally packaged trusted runtime"]
fn clean_profile_first_run_reuses_existing_model_chats_cancels_and_rolls_back() {
    let fixture = fixture();
    let journal = fixture.cfg.join("bootstrap-run.json");
    let mut run = BootstrapRun::new(
        "acceptance-run",
        "acceptance-owner",
        host_machine_id(),
        proposal(&fixture),
        RunOptions {
            mode: SetupMode::Simple,
            advanced: Default::default(),
        },
        1,
    );
    let mut backend = make_backend(&fixture);
    let outcome = advance(
        &mut run,
        &mut backend,
        &StreamControl::default(),
        &mut |_, _| {},
        Some(2),
        10,
    );
    match outcome {
        RunOutcome::Completed { handoff } => {
            assert!(
                handoff.binding_id.starts_with("hfb-bootstrap-"),
                "{}",
                handoff.binding_id
            );
            assert!(handoff.alias.starts_with("bootstrap-"), "{}", handoff.alias);
        }
        other => panic!("clean first run did not complete: {other:?}"),
    }
    assert_eq!(run.step, rc_runtime::bootstrap_run::RunStep::Done);
    assert!(run.verification.as_ref().is_some_and(|v| v.ok));
    let qualification = run.qualification.as_ref().expect("qualification report");
    assert_eq!(qualification.total(), 5);
    eprintln!(
        "ACCEPTANCE_QUALIFICATION: {}/{} failed={:?}",
        qualification.passed(),
        qualification.total(),
        qualification
            .failed_capabilities()
            .iter()
            .map(|capability| capability.id())
            .collect::<Vec<_>>()
    );
    // The runtime was installed from the verified local package into the clean profile store.
    let versions = backend.runtime_versions().expect("runtime versions");
    assert_eq!(versions.len(), 1);
    assert!(versions[0].active);
    let installed_runtime = versions[0].executable.clone();
    assert!(installed_runtime.starts_with(fixture.cfg.join("runtimes").join("llama.cpp")));
    // The existing model file stayed in place and was reused (no duplicate copy in profile).
    let model_path = fixture.library_root.join(&fixture.model_file_name);
    assert_eq!(
        std::fs::metadata(&model_path).unwrap().len(),
        proposal(&fixture).candidate.size_bytes
    );
    assert!(!fixture.cfg.join("models").exists());
    save_run(&journal, &run).unwrap();
    let reloaded = load_run(&journal).unwrap().unwrap();
    assert_eq!(reloaded.step, rc_runtime::bootstrap_run::RunStep::Done);
    assert_eq!(reloaded.qualification, run.qualification);

    // Restart between Load and Verify: a fresh backend hydrates from the journal,
    // reloads the vanished runtime once and still verifies and hands off.
    let mut restarted_run = run.clone();
    restarted_run.step = rc_runtime::bootstrap_run::RunStep::Verify;
    restarted_run.qualification = None;
    let mut restarted_backend = make_backend(&fixture);
    restarted_backend.hydrate_from_run(&restarted_run);
    let restarted_outcome = advance(
        &mut restarted_run,
        &mut restarted_backend,
        &StreamControl::default(),
        &mut |_, _| {},
        Some(2),
        11,
    );
    assert!(
        matches!(restarted_outcome, RunOutcome::Completed { .. }),
        "restart continuation failed: {restarted_outcome:?}"
    );
    assert!(
        restarted_run
            .qualification
            .as_ref()
            .is_some_and(|q| q.total() == 5)
    );
    if let Some(loaded) = restarted_run.loaded.clone() {
        restarted_backend.unload(&loaded);
    }

    // Real conversation through the installed verified runtime and the reused model.
    let capabilities = probe_llama_cpp(&installed_runtime, Duration::from_secs(15))
        .expect("installed runtime probe");
    let mut config = LlamaCppConfig::new(
        installed_runtime.clone(),
        model_path.clone(),
        "bootstrap-smollm2-360m-q8",
    );
    config.gpu = GpuSelection::CpuOnly;
    config.context_tokens = 2048;
    config.threads = Some(2);
    config.startup_timeout = Duration::from_secs(180);
    config.request_timeout = Duration::from_secs(180);
    let log = fixture.cfg.join("conversation.log");
    let mut server = LlamaServer::launch(&config, &capabilities, &log, &StreamControl::default())
        .expect("conversation server launch");
    assert!(server.health());
    let pid = server.pid().expect("server pid");
    let mut streamed = String::new();
    let reply = server
        .chat_stream(
            "Reply in one short sentence: the local setup is ready.",
            32,
            &StreamControl::default(),
            &mut |chunk| streamed.push_str(chunk),
        )
        .expect("real conversation reply");
    assert!(
        !reply.text.trim().is_empty() || !streamed.trim().is_empty(),
        "model must answer"
    );
    eprintln!(
        "ACCEPTANCE_CHAT: tokens={:?} first_token_ms={:?} total_ms={} reply={:?}",
        reply.answer_tokens,
        reply.first_token_ms,
        reply.total_ms,
        reply.text.trim()
    );
    // Cancelling a generation that is already running stops it cleanly.
    let control = StreamControl::default();
    control.cancel();
    let cancelled = server.chat_stream(
        "Write a long detailed paragraph about computers.",
        128,
        &control,
        &mut |_| {},
    );
    assert!(matches!(
        cancelled,
        Err(_)
            | Ok(rc_runtime::llama_cpp::LlamaReply {
                cancelled: true,
                ..
            })
    ));
    server.unload().unwrap();
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "unload must reap the server without orphan processes"
    );

    // Rollback of the completed run removes only what the run created; the
    // pre-existing model file is kept and the binding is deactivated.
    let report = match rollback(&mut run, &mut backend, 20) {
        RunOutcome::RolledBack { report } => report,
        other => panic!("rollback failed: {other:?}"),
    };
    assert!(report.removed_binding.is_some());
    assert!(
        model_path.is_file(),
        "existing model file must survive rollback"
    );
    assert!(run.rollback.is_some());
}

#[test]
#[ignore = "requires owner-approved existing SmolLM2 Q8_0 and a locally packaged trusted runtime"]
fn unavailable_model_disk_and_untrusted_runtime_do_not_fall_back_or_change_state() {
    let mut fixture = fixture();
    // Unavailable storage mount must fail honestly without creating a library or
    // falling back to the system disk.
    let mut run = BootstrapRun::new(
        "disk-run",
        "acceptance-owner",
        host_machine_id(),
        proposal(&fixture),
        RunOptions::default(),
        1,
    );
    let mut backend = make_backend(&fixture);
    let mut missing = proposal(&fixture);
    missing.storage = Some(StorageChoice {
        exact: None,
        mount: fixture
            ._dir
            .path()
            .join("detached-volume")
            .to_string_lossy()
            .to_string(),
        available_bytes: Some(10 * 1024 * 1024 * 1024),
    });
    run.proposal = missing;
    // Start after runtime installation is not needed: check the storage step directly
    // by using the real backend; the runtime installs first, then storage is refused.
    let outcome = advance(
        &mut run,
        &mut backend,
        &StreamControl::default(),
        &mut |_, _| {},
        Some(2),
        10,
    );
    assert!(
        matches!(
            outcome,
            RunOutcome::NeedsAttention { .. } | RunOutcome::NeedsStorageChoice { .. }
        ),
        "unexpected outcome: {outcome:?}"
    );
    assert!(!fixture.cfg.join("models").exists());

    // An untrusted local runtime package is refused before changing the store.
    fixture.runtime_package = fixture.cfg.join("not-a-package");
    std::fs::create_dir_all(&fixture.runtime_package).unwrap();
    let mut untrusted = make_backend(&fixture);
    let before = untrusted.runtime_versions().unwrap();
    let error = untrusted
        .install_local_runtime_package(&fixture.runtime_package.clone())
        .unwrap_err();
    assert!(
        error.starts_with("bootstrap.err.runtime_untrusted"),
        "{error}"
    );
    assert_eq!(untrusted.runtime_versions().unwrap().len(), before.len());
}
