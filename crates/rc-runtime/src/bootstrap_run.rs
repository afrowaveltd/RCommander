//! BA.4–BA.10 — approved bootstrap plan execution with durable journal,
//! resumable download, acceleration fallback, safe rollback and handoff.
//!
//! The engine is headless and backend-driven. It never performs privileged or
//! network operations itself: every side effect goes through `BootstrapRunBackend`.
//! A real backend wires the HF review/download, llama.cpp package helper and
//! registration; tests use a deterministic in-memory backend.

use crate::bootstrap::{
    BootstrapRuntime, ModelCandidate, SetupMode, SetupProposal, VerificationResult,
    storage_is_available,
};
use crate::bootstrap_qualification::QualificationReport;
use crate::maintenance::{MaintenanceRequest, validate_request};
use rc_llm::StreamControl;
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const BOOTSTRAP_RUN_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvancedOptions {
    /// `auto`, `cpu` or `gpu`.
    pub backend: String,
    pub threads: Option<u32>,
    pub context_tokens: Option<u64>,
    pub storage_mount: Option<String>,
}

impl Default for AdvancedOptions {
    fn default() -> Self {
        Self {
            backend: "auto".into(),
            threads: None,
            context_tokens: None,
            storage_mount: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunOptions {
    pub mode: SetupMode,
    pub advanced: AdvancedOptions,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            mode: SetupMode::Simple,
            advanced: AdvancedOptions::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveConfig {
    pub backend: String,
    pub threads: u32,
    pub context_tokens: u64,
    pub storage_mount: Option<String>,
}

/// Simple mode follows the reviewed proposal; Advanced may override within
/// bounds the model and hardware actually support.
pub fn effective_config(
    proposal: &SetupProposal,
    options: &RunOptions,
    available_threads: Option<u32>,
) -> Result<EffectiveConfig, String> {
    let mut config = EffectiveConfig {
        backend: if proposal.backend == "gpu" {
            "gpu".into()
        } else {
            "cpu".into()
        },
        threads: proposal.threads,
        context_tokens: proposal.context_tokens,
        storage_mount: proposal
            .storage
            .as_ref()
            .map(|storage| storage.mount.clone()),
    };
    if options.mode == SetupMode::Simple {
        return Ok(config);
    }
    let advanced = &options.advanced;
    match advanced.backend.as_str() {
        "auto" => {}
        "cpu" => config.backend = "cpu".into(),
        "gpu" => config.backend = "gpu".into(),
        _ => return Err("bootstrap.err.invalid_backend".into()),
    }
    if let Some(threads) = advanced.threads {
        let maximum = available_threads.unwrap_or(256).clamp(1, 256);
        if threads == 0 || threads > maximum {
            return Err("bootstrap.err.invalid_threads".into());
        }
        config.threads = threads;
    }
    if let Some(context) = advanced.context_tokens {
        if !(512..=131_072).contains(&context) || context > proposal.candidate.context_tokens {
            return Err("bootstrap.err.invalid_context".into());
        }
        config.context_tokens = context;
    }
    if let Some(mount) = &advanced.storage_mount {
        if mount.trim().is_empty() {
            return Err("bootstrap.err.invalid_storage".into());
        }
        config.storage_mount = Some(mount.clone());
    }
    Ok(config)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeCheck {
    Ready {
        program: String,
        version: Option<String>,
        gpu_backend: Option<String>,
    },
    Missing {
        /// Typed request for the bounded helper; executed only through it.
        install_request: Option<MaintenanceRequest>,
        detail: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestFile {
    pub path: String,
    pub size: u64,
    pub sha256: Option<String>,
}

/// The reviewed model manifest approved at resolve time. It lives in the run
/// journal so a restart restores the exact shards, their order, the projector
/// and the approved binding identity without resolving or downloading again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedManifest {
    pub repo_id: String,
    pub commit: String,
    pub variant: String,
    pub quantization: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    pub files: Vec<ManifestFile>,
    pub projector: Option<ManifestFile>,
    pub total_bytes: u64,
    #[serde(default)]
    pub library_id: Option<String>,
    #[serde(default)]
    pub receipt_id: Option<String>,
}

impl ApprovedManifest {
    pub fn validate(&self) -> Result<(), String> {
        if self.repo_id.trim().is_empty()
            || self.commit.trim().is_empty()
            || self.variant.trim().is_empty()
            || self.files.is_empty()
        {
            return Err("bootstrap.err.manifest_invalid".into());
        }
        let mut seen = std::collections::BTreeSet::new();
        for file in self.files.iter().chain(self.projector.iter()) {
            if !is_safe_relative(&file.path) || !seen.insert(file.path.to_ascii_lowercase()) {
                return Err("bootstrap.err.manifest_invalid".into());
            }
            if file.sha256.as_deref().is_some_and(|digest| {
                digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit())
            }) {
                return Err("bootstrap.err.manifest_invalid".into());
            }
        }
        let expected: u64 = self
            .files
            .iter()
            .chain(self.projector.iter())
            .map(|file| file.size)
            .sum();
        if expected != self.total_bytes {
            return Err("bootstrap.err.manifest_invalid".into());
        }
        Ok(())
    }

    pub fn first_file(&self) -> Option<&ManifestFile> {
        self.files.first()
    }
}

fn is_safe_relative(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.starts_with('\\')
        && !path.contains('\\')
        && !path.contains('\0')
        && !path.chars().any(|ch| ch.is_control())
        && std::path::Path::new(path)
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
}

pub fn manifest_matches_resolved(manifest: &ApprovedManifest, resolved: &ResolvedModel) -> bool {
    manifest.validate().is_ok()
        && manifest.repo_id == resolved.repo_id
        && manifest.commit == resolved.commit
        && manifest.total_bytes == resolved.size_bytes
        && manifest
            .files
            .first()
            .is_some_and(|file| file.path == resolved.file)
}

/// A later backend update may fill library identity or receipt id but must never
/// change the reviewed shards, order, projector, revision or variant.
pub fn manifest_keeps_approval(previous: &ApprovedManifest, next: &ApprovedManifest) -> bool {
    next.validate().is_ok()
        && next.repo_id == previous.repo_id
        && next.commit == previous.commit
        && next.variant == previous.variant
        && next.quantization == previous.quantization
        && next.files == previous.files
        && next.projector == previous.projector
        && next.total_bytes == previous.total_bytes
        && previous
            .library_id
            .as_deref()
            .is_none_or(|id| next.library_id.as_deref() == Some(id))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedModel {
    pub repo_id: String,
    pub file: String,
    pub commit: String,
    pub size_bytes: u64,
    pub license: String,
    pub gated: bool,
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageTarget {
    pub mount: String,
    pub library_root: String,
    pub available_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadedModel {
    pub library_root: String,
    pub relative_file: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredModel {
    pub binding_id: String,
    pub alias: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedModel {
    pub handle: String,
    pub backend: String,
    /// Loopback endpoint of the loaded local runtime, when known.
    pub base_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PromptProbe {
    pub ok: bool,
    pub answer_tokens: u64,
    pub first_token_ms: Option<u64>,
    pub tokens_per_second: Option<f64>,
    pub backend: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackReport {
    pub unloaded: bool,
    pub removed_binding: Option<String>,
    pub removed_profile: Option<String>,
    pub removed_downloaded_files: Vec<String>,
    pub kept_files: Vec<String>,
    pub notes: Vec<String>,
}

/// Side-effect boundary. Implementations must be identity-fenced and must not
/// delete pre-existing user files during rollback.
pub trait BootstrapRunBackend: Send {
    fn check_runtime(&mut self, runtime: BootstrapRuntime) -> RuntimeCheck;
    /// Called only after the owner approved the plan; a real backend forwards
    /// the typed request to the bounded maintenance helper.
    fn install_runtime(&mut self, request: &MaintenanceRequest) -> Result<String, String>;
    fn resolve_model(&mut self, candidate: &ModelCandidate) -> Result<ResolvedModel, String>;
    fn storage_target(&mut self, mount: &str, needed_bytes: u64) -> Result<StorageTarget, String>;
    /// Backends without exact-folder support cannot silently substitute a volume.
    fn exact_storage(
        &mut self,
        _root: &str,
        _identity: &crate::bootstrap::ExactLibrary,
        _needed: u64,
    ) -> Result<StorageTarget, String> {
        Err("bootstrap.err.storage_identity".into())
    }
    fn download(
        &mut self,
        resolved: &ResolvedModel,
        storage: &StorageTarget,
        control: &StreamControl,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<DownloadedModel, String>;
    fn register(
        &mut self,
        downloaded: &DownloadedModel,
        proposal: &SetupProposal,
        config: &EffectiveConfig,
        now_ms: u64,
    ) -> Result<RegisteredModel, String>;
    fn load(
        &mut self,
        registered: &RegisteredModel,
        config: &EffectiveConfig,
        program: &str,
    ) -> Result<LoadedModel, String>;
    fn prompt(&mut self, loaded: &LoadedModel) -> Result<PromptProbe, String>;
    /// Optional small practical qualification report for the loaded model.
    /// A missing report never blocks setup; it is honest evidence only.
    fn qualify(&mut self, _loaded: &LoadedModel) -> Option<QualificationReport> {
        None
    }
    fn unload(&mut self, loaded: &LoadedModel);
    fn rollback(&mut self, run: &BootstrapRun) -> RollbackReport;

    /// The approved manifest the backend resolved for this run, when it keeps one.
    fn approved_manifest(&self) -> Option<ApprovedManifest> {
        None
    }

    /// Relative paths published by the last download split into files created by
    /// this run and files that already existed and must never be rolled back.
    fn download_record(&self) -> (Vec<String>, Vec<String>) {
        (Vec::new(), Vec::new())
    }

    /// Whether `loaded` still names a live runtime in this backend instance. A
    /// backend after an application restart reports false so the run reloads
    /// instead of prompting a vanished process.
    fn is_loaded(&self, _loaded: &LoadedModel) -> bool {
        true
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunStep {
    Runtime,
    Model,
    Storage,
    Download,
    Register,
    Load,
    Verify,
    Done,
    RolledBack,
    NeedsAttention,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccelerationNotice {
    pub requested: String,
    pub detected: String,
    pub reason: String,
    pub suggested_backend: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapHandoff {
    pub qualification: String,
    pub binding_id: String,
    pub alias: String,
    pub runtime: BootstrapRuntime,
    pub system_prompt_key: String,
    pub allowed_tasks: Vec<String>,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BootstrapRun {
    pub version: u32,
    pub id: String,
    pub owner: String,
    pub machine_id: String,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub options: RunOptions,
    pub proposal: SetupProposal,
    pub step: RunStep,
    pub runtime_program: Option<String>,
    pub resolved: Option<ResolvedModel>,
    #[serde(default)]
    pub manifest: Option<ApprovedManifest>,
    #[serde(default)]
    pub created_files: Vec<String>,
    #[serde(default)]
    pub kept_files: Vec<String>,
    pub storage: Option<StorageTarget>,
    pub downloaded: Option<DownloadedModel>,
    pub registered: Option<RegisteredModel>,
    pub loaded: Option<LoadedModel>,
    pub verification: Option<VerificationResult>,
    #[serde(default)]
    pub qualification: Option<QualificationReport>,
    pub acceleration: Option<AccelerationNotice>,
    pub acceleration_history: Vec<AccelerationNotice>,
    pub pending_helper_request: Option<MaintenanceRequest>,
    pub failure: Option<String>,
    pub events: Vec<String>,
    pub rollback: Option<RollbackReport>,
    pub handoff: Option<BootstrapHandoff>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum RunOutcome {
    Completed {
        handoff: BootstrapHandoff,
    },
    NeedsRuntimeHelper {
        request: MaintenanceRequest,
        detail: String,
    },
    NeedsStorageChoice {
        mount: String,
        needed_bytes: u64,
        detail: String,
    },
    AccelerationFallback {
        notice: AccelerationNotice,
    },
    NeedsAttention {
        detail: String,
    },
    Cancelled,
    RolledBack {
        report: RollbackReport,
    },
}

impl BootstrapRun {
    pub fn new(
        id: impl Into<String>,
        owner: impl Into<String>,
        machine_id: impl Into<String>,
        proposal: SetupProposal,
        options: RunOptions,
        now_ms: u64,
    ) -> Self {
        Self {
            version: BOOTSTRAP_RUN_VERSION,
            id: id.into(),
            owner: owner.into(),
            machine_id: machine_id.into(),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            options,
            proposal,
            step: RunStep::Runtime,
            runtime_program: None,
            resolved: None,
            manifest: None,
            created_files: Vec::new(),
            kept_files: Vec::new(),
            storage: None,
            downloaded: None,
            registered: None,
            loaded: None,
            verification: None,
            qualification: None,
            acceleration: None,
            acceleration_history: Vec::new(),
            pending_helper_request: None,
            failure: None,
            events: Vec::new(),
            rollback: None,
            handoff: None,
        }
    }

    fn note(&mut self, event: impl Into<String>, now_ms: u64) {
        self.updated_at_ms = now_ms;
        self.events.push(event.into());
    }

    /// Apply the offered CPU alternative after a GPU failure or a mismatch.
    pub fn apply_cpu_fallback(&mut self, now_ms: u64) -> Result<(), String> {
        let Some(notice) = &self.acceleration else {
            return Err("bootstrap.err.no_acceleration_notice".into());
        };
        if notice.suggested_backend != "cpu" {
            return Err("bootstrap.err.no_cpu_alternative".into());
        }
        self.options.mode = SetupMode::Advanced;
        self.options.advanced.backend = "cpu".into();
        if self.loaded.is_some() {
            // The caller's backend will unload when loading the replacement.
            self.loaded = None;
        }
        self.note("acceleration_fallback_applied:cpu", now_ms);
        Ok(())
    }

    pub fn set_storage_mount(&mut self, mount: impl Into<String>) {
        self.options.mode = SetupMode::Advanced;
        self.options.advanced.storage_mount = Some(mount.into());
    }

    pub fn retry(&mut self) {
        self.failure = None;
        self.pending_helper_request = None;
    }
}

/// Continue from the persisted step until completion or an honest block.
pub fn advance(
    run: &mut BootstrapRun,
    backend: &mut dyn BootstrapRunBackend,
    control: &StreamControl,
    progress: &mut dyn FnMut(u64, u64),
    available_threads: Option<u32>,
    now_ms: u64,
) -> RunOutcome {
    if run.step == RunStep::Done || run.step == RunStep::RolledBack {
        return RunOutcome::Completed {
            handoff: run.handoff.clone().unwrap_or_else(|| BootstrapHandoff {
                qualification: "bootstrap.local-ai-setup".into(),
                binding_id: String::new(),
                alias: String::new(),
                runtime: BootstrapRuntime::LlamaCpp,
                system_prompt_key: "bootstrap.agent.system".into(),
                allowed_tasks: Vec::new(),
                created_at_ms: now_ms,
            }),
        };
    }
    let mut reloads_after_restart = 0u32;
    loop {
        if control.is_cancelled() {
            run.note("cancelled", now_ms);
            return RunOutcome::Cancelled;
        }
        let config = match effective_config(&run.proposal, &run.options, available_threads) {
            Ok(config) => config,
            Err(detail) => {
                run.failure = Some(detail.clone());
                return RunOutcome::NeedsAttention { detail };
            }
        };
        match run.step {
            RunStep::Runtime => {
                let check = backend.check_runtime(run.proposal.runtime);
                match check {
                    RuntimeCheck::Ready {
                        program,
                        version: _,
                        gpu_backend: _,
                    } => {
                        run.runtime_program = Some(program);
                        run.pending_helper_request = None;
                        run.step = RunStep::Model;
                        run.note("runtime_ready", now_ms);
                    }
                    RuntimeCheck::Missing {
                        install_request,
                        detail,
                    } => {
                        let Some(request) = install_request else {
                            run.failure = Some(detail.clone());
                            return RunOutcome::NeedsAttention { detail };
                        };
                        if let Err(error) = validate_request(
                            &request,
                            &run.machine_id,
                            now_ms.min(i64::MAX as u64) as i64,
                        ) {
                            let detail = format!("bootstrap.err.helper_request:{error:?}");
                            run.failure = Some(detail.clone());
                            return RunOutcome::NeedsAttention { detail };
                        }
                        match backend.install_runtime(&request) {
                            Ok(program) => {
                                run.runtime_program = Some(program);
                                run.pending_helper_request = None;
                                run.step = RunStep::Model;
                                run.note("runtime_installed_by_helper", now_ms);
                            }
                            Err(detail) => {
                                run.pending_helper_request = Some(request.clone());
                                run.failure = None;
                                run.note("runtime_helper_pending", now_ms);
                                return RunOutcome::NeedsRuntimeHelper { request, detail };
                            }
                        }
                    }
                }
            }
            RunStep::Model => match backend.resolve_model(&run.proposal.candidate) {
                Ok(resolved) => {
                    if let Some(manifest) = backend.approved_manifest() {
                        if !manifest_matches_resolved(&manifest, &resolved) {
                            let detail = "bootstrap.err.manifest_invalid".to_string();
                            run.failure = Some(detail.clone());
                            return RunOutcome::NeedsAttention { detail };
                        }
                        run.manifest = Some(manifest);
                    } else if let Some(manifest) = &run.manifest
                        && !manifest_matches_resolved(manifest, &resolved)
                    {
                        let detail = "bootstrap.err.manifest_invalid".to_string();
                        run.failure = Some(detail.clone());
                        return RunOutcome::NeedsAttention { detail };
                    }
                    run.resolved = Some(resolved);
                    run.step = RunStep::Storage;
                    run.note("model_resolved", now_ms);
                }
                Err(detail) => {
                    run.failure = Some(detail.clone());
                    return RunOutcome::NeedsAttention { detail };
                }
            },
            RunStep::Storage => {
                let Some(resolved) = run.resolved.clone() else {
                    run.step = RunStep::Model;
                    continue;
                };
                // The exact reviewed size must fit BEFORE any download starts.
                let needed = resolved
                    .size_bytes
                    .saturating_add(resolved.size_bytes / 10)
                    .saturating_add(512 * 1024 * 1024);
                let mount = config.storage_mount.clone().unwrap_or_default();
                if mount.is_empty() {
                    let detail = "bootstrap.err.storage_missing".to_string();
                    run.failure = Some(detail.clone());
                    return RunOutcome::NeedsStorageChoice {
                        mount,
                        needed_bytes: needed,
                        detail,
                    };
                }
                let exact = run
                    .proposal
                    .storage
                    .as_ref()
                    .filter(|choice| choice.mount == mount)
                    .and_then(|choice| choice.exact.as_ref());
                let target = match exact {
                    Some(identity) => backend.exact_storage(&mount, identity, needed),
                    None => backend.storage_target(&mount, needed),
                };
                match target {
                    Ok(target) => {
                        run.storage = Some(target);
                        if let Some(manifest) = backend.approved_manifest() {
                            let kept = match &run.manifest {
                                Some(existing) => manifest_keeps_approval(existing, &manifest),
                                None => run.resolved.as_ref().is_none_or(|resolved| {
                                    manifest_matches_resolved(&manifest, resolved)
                                }),
                            };
                            if !kept {
                                let detail = "bootstrap.err.manifest_invalid".to_string();
                                run.failure = Some(detail.clone());
                                return RunOutcome::NeedsAttention { detail };
                            }
                            run.manifest = Some(manifest);
                        }
                        run.step = RunStep::Download;
                        run.note("storage_checked", now_ms);
                    }
                    Err(detail) => {
                        run.failure = None;
                        return RunOutcome::NeedsStorageChoice {
                            mount,
                            needed_bytes: needed,
                            detail,
                        };
                    }
                }
            }
            RunStep::Download => {
                let (Some(resolved), Some(storage)) = (run.resolved.clone(), run.storage.clone())
                else {
                    run.step = RunStep::Model;
                    continue;
                };
                let result = backend.download(&resolved, &storage, control, progress);
                if control.is_cancelled() {
                    run.note("download_cancelled", now_ms);
                    return RunOutcome::Cancelled;
                }
                match result {
                    Ok(downloaded) => {
                        let (created, preexisting) = backend.download_record();
                        for path in created {
                            if is_safe_relative(&path) && !run.created_files.contains(&path) {
                                run.created_files.push(path);
                            }
                        }
                        for path in preexisting {
                            if is_safe_relative(&path) && !run.kept_files.contains(&path) {
                                run.kept_files.push(path);
                            }
                        }
                        if let Some(manifest) = backend.approved_manifest() {
                            let kept = match &run.manifest {
                                Some(existing) => manifest_keeps_approval(existing, &manifest),
                                None => run.resolved.as_ref().is_none_or(|resolved| {
                                    manifest_matches_resolved(&manifest, resolved)
                                }),
                            };
                            if !kept {
                                let detail = "bootstrap.err.manifest_invalid".to_string();
                                run.failure = Some(detail.clone());
                                return RunOutcome::NeedsAttention { detail };
                            }
                            run.manifest = Some(manifest);
                        }
                        run.downloaded = Some(downloaded);
                        run.step = RunStep::Register;
                        run.note("download_verified", now_ms);
                    }
                    Err(detail) => {
                        run.failure = Some(detail.clone());
                        return RunOutcome::NeedsAttention { detail };
                    }
                }
            }
            RunStep::Register => {
                let Some(downloaded) = run.downloaded.clone() else {
                    run.step = RunStep::Download;
                    continue;
                };
                match backend.register(&downloaded, &run.proposal, &config, now_ms) {
                    Ok(registered) => {
                        run.registered = Some(registered);
                        run.step = RunStep::Load;
                        run.note("registered", now_ms);
                    }
                    Err(detail) => {
                        run.failure = Some(detail.clone());
                        return RunOutcome::NeedsAttention { detail };
                    }
                }
            }
            RunStep::Load => {
                let Some(registered) = run.registered.clone() else {
                    run.step = RunStep::Register;
                    continue;
                };
                let program = run.runtime_program.clone().unwrap_or_default();
                // Loading a replacement backend starts clean: the backend owns
                // stopping any previous child during load.
                let requested_gpu = config.backend == "gpu" || config.backend == "auto";
                match backend.load(&registered, &config, &program) {
                    Ok(loaded) => {
                        run.loaded = Some(loaded);
                        run.acceleration = None;
                        run.failure = None;
                        run.step = RunStep::Verify;
                        run.note("loaded", now_ms);
                    }
                    Err(detail) => {
                        if requested_gpu {
                            let notice = AccelerationNotice {
                                requested: config.backend.clone(),
                                detected: "load_failed".into(),
                                reason: detail.clone(),
                                suggested_backend: "cpu".into(),
                            };
                            run.acceleration_history.push(notice.clone());
                            run.acceleration = Some(notice.clone());
                            run.failure = None;
                            run.note("acceleration_load_failed", now_ms);
                            return RunOutcome::AccelerationFallback { notice };
                        }
                        run.failure = Some(detail.clone());
                        return RunOutcome::NeedsAttention { detail };
                    }
                }
            }
            RunStep::Verify => {
                if let Some(loaded) = run.loaded.clone()
                    && !backend.is_loaded(&loaded)
                {
                    // The runtime from a previous process is gone after a
                    // restart; reload it before prompting instead of asking
                    // a vanished server. One reload is allowed; a backend
                    // that still reports no live runtime stops honestly
                    // instead of looping.
                    reloads_after_restart += 1;
                    if reloads_after_restart > 1 {
                        let detail = "bootstrap.err.not_loaded".to_string();
                        run.failure = Some(detail.clone());
                        return RunOutcome::NeedsAttention { detail };
                    }
                    run.loaded = None;
                    run.step = RunStep::Load;
                    run.note("reload_after_restart", now_ms);
                    continue;
                }
                let Some(loaded) = run.loaded.clone() else {
                    run.step = RunStep::Load;
                    continue;
                };
                let probe = backend.prompt(&loaded);
                let requested_gpu = config.backend == "gpu" || config.backend == "auto";
                let probe_backend = probe
                    .as_ref()
                    .map(|probe| probe.backend.to_ascii_lowercase())
                    .unwrap_or_default();
                let gpu_worked = probe_backend.contains("gpu")
                    || probe_backend.contains("vulkan")
                    || probe_backend.contains("cuda")
                    || probe_backend.contains("rocm")
                    || probe_backend.contains("metal");
                if requested_gpu && (!gpu_worked || probe.is_err()) {
                    let notice = AccelerationNotice {
                        requested: config.backend.clone(),
                        detected: probe
                            .as_ref()
                            .map(|probe| probe.backend.clone())
                            .unwrap_or_else(|_| "prompt_failed".into()),
                        reason: probe
                            .as_ref()
                            .err()
                            .cloned()
                            .unwrap_or_else(|| "bootstrap.reason.gpu_not_used".into()),
                        suggested_backend: "cpu".into(),
                    };
                    run.acceleration_history.push(notice.clone());
                    run.acceleration = Some(notice.clone());
                    run.loaded = None;
                    run.failure = None;
                    run.note("acceleration_unverified", now_ms);
                    return RunOutcome::AccelerationFallback { notice };
                }
                match probe {
                    Ok(probe) if probe.ok && probe.answer_tokens > 0 => {
                        let result = VerificationResult {
                            ok: true,
                            runtime: run.proposal.runtime,
                            model: Some(
                                run.registered
                                    .as_ref()
                                    .map(|registered| registered.alias.clone())
                                    .unwrap_or_default(),
                            ),
                            backend: probe.backend.clone(),
                            tokens_per_second_tenths: probe
                                .tokens_per_second
                                .map(|speed| (speed * 10.0).round() as u64),
                            first_token_ms: probe.first_token_ms,
                            detail_key: "bootstrap.status.verified".into(),
                        };
                        run.verification = Some(result);
                        if run.qualification.is_none() {
                            run.qualification = backend.qualify(&loaded);
                        }
                        let registered = run.registered.clone();
                        let handoff = BootstrapHandoff {
                            qualification: "bootstrap.local-ai-setup".into(),
                            binding_id: registered
                                .as_ref()
                                .map(|registered| registered.binding_id.clone())
                                .unwrap_or_default(),
                            alias: registered
                                .as_ref()
                                .map(|registered| registered.alias.clone())
                                .unwrap_or_default(),
                            runtime: run.proposal.runtime,
                            system_prompt_key: "bootstrap.agent.system".into(),
                            allowed_tasks: vec![
                                "inspect".into(),
                                "recommend".into(),
                                "setup".into(),
                                "verify".into(),
                                "tune".into(),
                                "repair".into(),
                            ],
                            created_at_ms: now_ms,
                        };
                        run.handoff = Some(handoff.clone());
                        run.acceleration = None;
                        run.failure = None;
                        run.step = RunStep::Done;
                        run.note("verified_handoff_ready", now_ms);
                        return RunOutcome::Completed { handoff };
                    }
                    Ok(_probe) => {
                        let detail = "bootstrap.err.verify_incomplete";
                        run.failure = Some(detail.into());
                        return RunOutcome::NeedsAttention {
                            detail: detail.into(),
                        };
                    }
                    Err(detail) => {
                        run.failure = Some(detail.clone());
                        return RunOutcome::NeedsAttention { detail };
                    }
                }
            }
            RunStep::Done | RunStep::RolledBack => unreachable!("handled before the loop"),
            RunStep::NeedsAttention => {
                run.failure = None;
                run.step = RunStep::Verify;
            }
        }
    }
}

/// Roll back only what this run created; pre-existing model files stay.
pub fn rollback(
    run: &mut BootstrapRun,
    backend: &mut dyn BootstrapRunBackend,
    now_ms: u64,
) -> RunOutcome {
    let report = backend.rollback(run);
    run.step = RunStep::RolledBack;
    run.handoff = None;
    run.verification = None;
    run.loaded = None;
    run.events.push("rolled_back".into());
    run.updated_at_ms = now_ms;
    run.rollback = Some(report.clone());
    RunOutcome::RolledBack { report }
}

pub fn save_run(path: &Path, run: &BootstrapRun) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|_| "bootstrap.err.journal_write".to_string())?;
    }
    let bytes =
        serde_json::to_vec_pretty(run).map_err(|_| "bootstrap.err.journal_write".to_string())?;
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, bytes).map_err(|_| "bootstrap.err.journal_write".to_string())?;
    std::fs::rename(&temporary, path).map_err(|_| "bootstrap.err.journal_write".to_string())
}

pub fn load_run(path: &Path) -> Result<Option<BootstrapRun>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("bootstrap.err.journal_read".into()),
    };
    let run: BootstrapRun =
        serde_json::from_str(&text).map_err(|_| "bootstrap.err.journal_read".to_string())?;
    if run.version != BOOTSTRAP_RUN_VERSION {
        return Err("bootstrap.err.journal_version".into());
    }
    Ok(Some(run))
}

pub fn clear_run(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("bootstrap.err.journal_write".into()),
    }
}

/// Check that a proposed storage mount still fits the exact reviewed size;
/// used by the UI before applying a different volume.
pub fn storage_still_fits(
    inventory: &crate::bootstrap::SystemInventory,
    mount: &str,
    needed_bytes: u64,
) -> Result<(), String> {
    storage_is_available(inventory, mount, needed_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bootstrap::{
        BootstrapWizard, DiskInfo, PlannedChange, SetupProposal, SystemInventory,
    };
    use std::collections::BTreeMap;

    struct FixtureBackend {
        runtime_present: bool,
        helper_available: bool,
        install_attempts: usize,
        model_size: u64,
        storages: BTreeMap<String, u64>,
        download_calls: usize,
        partial_bytes: u64,
        files: Vec<String>,
        bindings: Vec<String>,
        load_gpu_fails: bool,
        prompt_fails: bool,
        prompt_backend_override: Option<String>,
        active: Option<String>,
        unloaded: usize,
        manifest: Option<ApprovedManifest>,
        download_record: (Vec<String>, Vec<String>),
        live: bool,
        load_sets_live: bool,
        load_calls: usize,
        qualification: Option<QualificationReport>,
    }

    impl FixtureBackend {
        fn new() -> Self {
            let mut storages = BTreeMap::new();
            storages.insert("/home".to_string(), 200 * 1024 * 1024 * 1024);
            storages.insert("/data".to_string(), 800 * 1024 * 1024 * 1024);
            Self {
                runtime_present: true,
                helper_available: true,
                install_attempts: 0,
                model_size: 270 * 1024 * 1024,
                storages,
                download_calls: 0,
                partial_bytes: 0,
                files: Vec::new(),
                bindings: Vec::new(),
                load_gpu_fails: false,
                prompt_fails: false,
                prompt_backend_override: None,
                active: None,
                unloaded: 0,
                manifest: None,
                download_record: (Vec::new(), Vec::new()),
                live: true,
                load_sets_live: true,
                load_calls: 0,
                qualification: None,
            }
        }
    }

    impl BootstrapRunBackend for FixtureBackend {
        fn check_runtime(&mut self, _runtime: BootstrapRuntime) -> RuntimeCheck {
            if self.runtime_present {
                RuntimeCheck::Ready {
                    program: "/fixture/llama-server".into(),
                    version: Some("fixture".into()),
                    gpu_backend: None,
                }
            } else {
                let digest = "a".repeat(64);
                RuntimeCheck::Missing {
                    install_request: Some(MaintenanceRequest {
                        version: crate::maintenance::MAINTENANCE_VERSION,
                        request_id: "req-runtime-1".into(),
                        owner: "alice".into(),
                        machine_id: "machine-1".into(),
                        kind: crate::maintenance::MaintenanceKind::RuntimePackageInstall,
                        targets: vec![if cfg!(windows) {
                            "C:\\Users\\alice\\AppData\\Local\\RCommander\\llama-runtime".into()
                        } else {
                            "/home/alice/.local/share/rcommander/llama-runtime".into()
                        }],
                        artifact_sha256: Some(digest),
                        package_version: Some("fixture-1".into()),
                        current_state: "runtime-missing".into(),
                        expires_at: 10_000_000,
                    }),
                    detail: "runtime missing".into(),
                }
            }
        }

        fn install_runtime(&mut self, _request: &MaintenanceRequest) -> Result<String, String> {
            self.install_attempts += 1;
            if self.helper_available {
                self.runtime_present = true;
                Ok("/fixture/llama-server".into())
            } else {
                Err("bootstrap.err.helper_unavailable".into())
            }
        }

        fn resolve_model(&mut self, candidate: &ModelCandidate) -> Result<ResolvedModel, String> {
            Ok(ResolvedModel {
                repo_id: candidate.repo_id.clone(),
                file: candidate.file.clone(),
                commit: "0123456789abcdef".into(),
                size_bytes: self.model_size,
                license: candidate.license.clone(),
                gated: false,
                sha256: None,
            })
        }

        fn storage_target(&mut self, mount: &str, needed: u64) -> Result<StorageTarget, String> {
            let Some(available) = self.storages.get(mount) else {
                return Err("bootstrap.err.storage_missing".into());
            };
            if *available < needed {
                return Err("bootstrap.err.storage_short".into());
            }
            Ok(StorageTarget {
                mount: mount.into(),
                library_root: format!("{mount}/models"),
                available_bytes: *available,
            })
        }

        fn download(
            &mut self,
            resolved: &ResolvedModel,
            storage: &StorageTarget,
            control: &StreamControl,
            progress: &mut dyn FnMut(u64, u64),
        ) -> Result<DownloadedModel, String> {
            self.download_calls += 1;
            let total = resolved.size_bytes;
            let mut done = self.partial_bytes.min(total);
            while done < total {
                if control.is_cancelled() {
                    self.partial_bytes = done;
                    return Err("bootstrap.err.cancelled".into());
                }
                let chunk = (total - done).min(total / 4 + 1);
                done += chunk;
                self.partial_bytes = done;
                progress(done, total);
                if done < total {
                    // One chunk per call keeps the test deterministic; a
                    // cancel check between chunks models a dropped connection.
                    if self.partial_bytes >= total / 2
                        && self.download_calls == 1
                        && control.is_cancelled()
                    {
                        return Err("bootstrap.err.cancelled".into());
                    }
                }
            }
            let file = format!("{}/{}", storage.library_root, resolved.file);
            if !self.files.contains(&file) {
                self.files.push(file.clone());
            }
            self.partial_bytes = 0;
            Ok(DownloadedModel {
                library_root: storage.library_root.clone(),
                relative_file: resolved.file.clone(),
                size_bytes: total,
            })
        }

        fn register(
            &mut self,
            downloaded: &DownloadedModel,
            _proposal: &SetupProposal,
            _config: &EffectiveConfig,
            _now_ms: u64,
        ) -> Result<RegisteredModel, String> {
            let alias = "bootstrap-fixture".to_string();
            let binding_id = format!("hfb-{}-{}", alias, downloaded.size_bytes);
            if !self.bindings.contains(&binding_id) {
                self.bindings.push(binding_id.clone());
            }
            Ok(RegisteredModel { binding_id, alias })
        }

        fn load(
            &mut self,
            registered: &RegisteredModel,
            config: &EffectiveConfig,
            _program: &str,
        ) -> Result<LoadedModel, String> {
            if self.load_gpu_fails && (config.backend == "gpu" || config.backend == "auto") {
                return Err("bootstrap.err.gpu_load_failed".into());
            }
            let backend = if config.backend == "gpu" || config.backend == "auto" {
                "Vulkan"
            } else {
                "CPU"
            };
            self.load_calls += 1;
            self.active = Some(registered.binding_id.clone());
            if self.load_sets_live {
                self.live = true;
            }
            Ok(LoadedModel {
                handle: format!("handle-{}", registered.binding_id),
                backend: backend.into(),
                base_url: Some("http://127.0.0.1:18080".into()),
            })
        }

        fn prompt(&mut self, loaded: &LoadedModel) -> Result<PromptProbe, String> {
            if self.prompt_fails {
                return Err("bootstrap.err.prompt_failed".into());
            }
            Ok(PromptProbe {
                ok: true,
                answer_tokens: 8,
                first_token_ms: Some(90),
                tokens_per_second: Some(21.5),
                backend: self
                    .prompt_backend_override
                    .clone()
                    .unwrap_or_else(|| loaded.backend.clone()),
            })
        }

        fn qualify(&mut self, _loaded: &LoadedModel) -> Option<QualificationReport> {
            self.qualification.clone()
        }

        fn unload(&mut self, _loaded: &LoadedModel) {
            self.unloaded += 1;
            self.active = None;
        }

        fn rollback(&mut self, run: &BootstrapRun) -> RollbackReport {
            let mut report = RollbackReport::default();
            if let Some(loaded) = &run.loaded {
                self.unload(loaded);
                report.unloaded = true;
            }
            if let Some(registered) = &run.registered {
                self.bindings
                    .retain(|binding| binding != &registered.binding_id);
                report.removed_binding = Some(registered.binding_id.clone());
            }
            if let Some(downloaded) = &run.downloaded {
                let file = format!("{}/{}", downloaded.library_root, downloaded.relative_file);
                if self.files.iter().any(|existing| existing == &file) {
                    self.files.retain(|existing| existing != &file);
                    report.removed_downloaded_files.push(file);
                }
            }
            // A model that existed before the run is never touched.
            report.kept_files = vec!["pre-existing-library-model".into()];
            report
        }

        fn approved_manifest(&self) -> Option<ApprovedManifest> {
            self.manifest.clone()
        }

        fn download_record(&self) -> (Vec<String>, Vec<String>) {
            self.download_record.clone()
        }

        fn is_loaded(&self, _loaded: &LoadedModel) -> bool {
            self.live
        }
    }

    fn fixture_proposal(backend: &str) -> SetupProposal {
        let mut inventory = SystemInventory {
            os: "linux".into(),
            arch: "x86_64".into(),
            os_version: Some("Fixture".into()),
            cpu: crate::bootstrap::CpuInfo {
                model: Some("Fixture CPU".into()),
                physical_cores: Some(4),
                logical_cores: Some(8),
                features: vec!["avx2".into()],
            },
            ram_total: Some(16 * 1024 * 1024 * 1024),
            ram_available: Some(8 * 1024 * 1024 * 1024),
            gpus: vec![],
            disks: vec![
                DiskInfo {
                    mount: "/home".into(),
                    label: "Home".into(),
                    total: Some(500 * 1024 * 1024 * 1024),
                    available: Some(200 * 1024 * 1024 * 1024),
                    removable: false,
                },
                DiskInfo {
                    mount: "/data".into(),
                    label: "Data".into(),
                    total: Some(1024 * 1024 * 1024 * 1024),
                    available: Some(800 * 1024 * 1024 * 1024),
                    removable: false,
                },
            ],
            runtimes: vec![],
            existing_models: vec![],
            proxy_configured: false,
            offline: None,
            unknowns: vec![],
        };
        inventory.runtimes.push(crate::bootstrap::RuntimePresence {
            runtime: BootstrapRuntime::LlamaCpp,
            present: true,
            version: None,
            path: None,
            installed_models: 0,
            note: None,
        });
        let mut wizard = BootstrapWizard::new();
        wizard.set_inventory(inventory);
        let mut proposal = wizard.build_proposal().unwrap();
        proposal.backend = backend.into();
        proposal.changes = vec![PlannedChange::AddCatalogueProfile {
            alias: "bootstrap-fixture".into(),
        }];
        proposal
    }

    fn fresh_run() -> BootstrapRun {
        BootstrapRun::new(
            "run-1",
            "alice",
            "machine-1",
            fixture_proposal("cpu"),
            RunOptions::default(),
            1,
        )
    }

    #[test]
    fn approved_plan_runs_in_simple_mode_and_hands_off_with_durable_journal() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("bootstrap-run.json");
        let mut run = fresh_run();
        let mut backend = FixtureBackend::new();
        let control = StreamControl::default();
        let mut progress = Vec::new();
        let outcome = advance(
            &mut run,
            &mut backend,
            &control,
            &mut |done, total| progress.push((done, total)),
            Some(8),
            2,
        );
        match outcome {
            RunOutcome::Completed { handoff } => {
                assert_eq!(handoff.qualification, "bootstrap.local-ai-setup");
                assert_eq!(handoff.alias, "bootstrap-fixture");
                assert!(handoff.allowed_tasks.contains(&"inspect".to_string()));
                assert!(!handoff.allowed_tasks.contains(&"browse".to_string()));
            }
            other => panic!("expected completion, got {other:?}"),
        }
        assert_eq!(run.step, RunStep::Done);
        assert_eq!(run.verification.as_ref().unwrap().backend, "CPU");
        assert_eq!(
            run.verification.as_ref().unwrap().tokens_per_second_tenths,
            Some(215)
        );
        assert_eq!(backend.download_calls, 1);
        assert_eq!(
            progress.last().copied(),
            Some((270 * 1024 * 1024, 270 * 1024 * 1024))
        );
        assert!(run.events.contains(&"verified_handoff_ready".to_string()));
        save_run(&journal, &run).unwrap();
        let loaded = load_run(&journal).unwrap().unwrap();
        assert_eq!(loaded.step, RunStep::Done);
        assert_eq!(loaded.handoff, run.handoff);
        clear_run(&journal).unwrap();
        assert!(load_run(&journal).unwrap().is_none());
        // Simple mode ignores advanced overrides even if they were present.
        let mut simple = fresh_run();
        simple.options.advanced.threads = Some(999);
        simple.options.advanced.backend = "gpu".into();
        assert_eq!(
            effective_config(&simple.proposal, &simple.options, Some(8))
                .unwrap()
                .threads,
            4
        );
        assert_eq!(
            effective_config(&simple.proposal, &simple.options, Some(8))
                .unwrap()
                .backend,
            "cpu"
        );
    }

    #[test]
    fn practical_qualification_is_recorded_in_journal_without_blocking_handoff() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("bootstrap-run.json");
        let mut run = fresh_run();
        let mut backend = FixtureBackend::new();
        backend.qualification = Some(crate::bootstrap_qualification::run_bootstrap_qualification(
            "weak",
            7,
            |_| Ok("wrong answer".into()),
        ));
        let outcome = advance(
            &mut run,
            &mut backend,
            &StreamControl::default(),
            &mut |_, _| {},
            Some(8),
            2,
        );
        assert!(matches!(outcome, RunOutcome::Completed { .. }));
        let report = run.qualification.as_ref().expect("qualification report");
        assert_eq!(report.total(), 5);
        assert_eq!(report.passed(), 0);
        assert!(!report.all_passed());
        assert_eq!(report.failed_capabilities().len(), 5);
        save_run(&journal, &run).unwrap();
        let reloaded = load_run(&journal).unwrap().unwrap();
        assert_eq!(reloaded.qualification, run.qualification);
    }

    #[test]
    fn advanced_options_are_bounded_and_invalid_values_are_refused() {
        let proposal = fixture_proposal("cpu");
        let mut options = RunOptions {
            mode: SetupMode::Advanced,
            advanced: AdvancedOptions {
                backend: "gpu".into(),
                threads: Some(6),
                context_tokens: Some(8192),
                storage_mount: Some("/data".into()),
            },
        };
        // Context cannot exceed the candidate's documented window (8192 here
        // equals it, so test a larger value).
        options.advanced.context_tokens = Some(8192);
        let config = effective_config(&proposal, &options, Some(8)).unwrap();
        assert_eq!(config.backend, "gpu");
        assert_eq!(config.threads, 6);
        assert_eq!(config.context_tokens, 8192);
        assert_eq!(config.storage_mount.as_deref(), Some("/data"));
        for bad in [
            AdvancedOptions {
                backend: "tpu".into(),
                ..Default::default()
            },
            AdvancedOptions {
                threads: Some(0),
                ..Default::default()
            },
            AdvancedOptions {
                threads: Some(9),
                ..Default::default()
            },
            AdvancedOptions {
                context_tokens: Some(256),
                ..Default::default()
            },
            AdvancedOptions {
                context_tokens: Some(131_072),
                ..Default::default()
            },
            AdvancedOptions {
                storage_mount: Some(" ".into()),
                ..Default::default()
            },
        ] {
            let options = RunOptions {
                mode: SetupMode::Advanced,
                advanced: bad,
            };
            assert!(effective_config(&proposal, &options, Some(8)).is_err());
        }
    }

    #[test]
    fn missing_runtime_yields_a_typed_helper_request_and_resumes_after_install() {
        let mut run = fresh_run();
        let mut backend = FixtureBackend::new();
        backend.runtime_present = false;
        backend.helper_available = false;
        let control = StreamControl::default();
        let first = advance(
            &mut run,
            &mut backend,
            &control,
            &mut |_, _| {},
            Some(8),
            100,
        );
        match first {
            RunOutcome::NeedsRuntimeHelper { request, detail } => {
                assert_eq!(
                    request.kind,
                    crate::maintenance::MaintenanceKind::RuntimePackageInstall
                );
                assert_eq!(request.owner, "alice");
                assert_eq!(detail, "bootstrap.err.helper_unavailable");
                assert!(validate_request(&request, "machine-1", 100).is_ok());
            }
            other => panic!("expected helper request, got {other:?}"),
        }
        assert_eq!(run.step, RunStep::Runtime);
        assert!(run.pending_helper_request.is_some());
        assert_eq!(backend.download_calls, 0);
        // Nothing was downloaded or registered before the runtime existed.
        save_run(&tempfile::tempdir().unwrap().path().join("run.json"), &run).unwrap();
        backend.helper_available = true;
        let second = advance(
            &mut run,
            &mut backend,
            &control,
            &mut |_, _| {},
            Some(8),
            200,
        );
        assert!(matches!(second, RunOutcome::Completed { .. }));
        assert!(run.pending_helper_request.is_none());
        assert_eq!(
            run.events
                .iter()
                .filter(|event| *event == "runtime_installed_by_helper")
                .count(),
            1
        );
    }

    #[test]
    fn exact_reviewed_size_is_checked_before_download_and_storage_can_be_changed() {
        let mut run = fresh_run();
        let mut backend = FixtureBackend::new();
        // The Hub reports a larger exact size than the starter estimate; the
        // small first volume no longer fits, and no download may have started.
        backend.model_size = 150 * 1024 * 1024 * 1024;
        backend
            .storages
            .insert("/home".into(), 120 * 1024 * 1024 * 1024);
        backend
            .storages
            .insert("/data".into(), 400 * 1024 * 1024 * 1024);
        let control = StreamControl::default();
        let outcome = advance(
            &mut run,
            &mut backend,
            &control,
            &mut |_, _| {},
            Some(8),
            10,
        );
        match outcome {
            RunOutcome::NeedsStorageChoice {
                mount,
                needed_bytes,
                ..
            } => {
                assert_eq!(mount, "/home");
                assert!(needed_bytes > 150 * 1024 * 1024 * 1024);
            }
            other => panic!("expected storage choice, got {other:?}"),
        }
        assert_eq!(run.step, RunStep::Storage);
        assert_eq!(backend.download_calls, 0, "no download before storage fits");
        run.set_storage_mount("/data");
        let outcome = advance(
            &mut run,
            &mut backend,
            &control,
            &mut |_, _| {},
            Some(8),
            20,
        );
        assert!(matches!(outcome, RunOutcome::Completed { .. }));
        assert_eq!(run.storage.as_ref().unwrap().mount, "/data");
        assert_eq!(backend.download_calls, 1);
    }

    #[test]
    fn cancelled_download_resumes_from_partial_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bootstrap-run.json");
        let mut run = fresh_run();
        let mut backend = FixtureBackend::new();
        let control = StreamControl::default();
        // Cancel once the first chunk is reported.
        let outcome = advance(
            &mut run,
            &mut backend,
            &control,
            &mut |done, total| {
                if done < total {
                    control.cancel();
                }
            },
            Some(8),
            30,
        );
        assert_eq!(outcome, RunOutcome::Cancelled);
        assert_eq!(run.step, RunStep::Download);
        assert_eq!(backend.partial_bytes, 270 * 1024 * 1024 / 4 + 1);
        save_run(&path, &run).unwrap();
        // Restart: the persisted journal resumes the same step with partial bytes.
        let mut resumed = load_run(&path).unwrap().unwrap();
        let resume_control = StreamControl::default();
        let outcome = advance(
            &mut resumed,
            &mut backend,
            &resume_control,
            &mut |_, _| {},
            Some(8),
            40,
        );
        assert!(matches!(outcome, RunOutcome::Completed { .. }));
        assert_eq!(backend.download_calls, 2);
        assert_eq!(resumed.step, RunStep::Done);
    }

    #[test]
    fn broken_acceleration_offers_cpu_fallback_and_rollback_keeps_old_files() {
        // Load failure on GPU offers a CPU alternative; applying it finishes.
        let mut run = fresh_run();
        run.proposal.backend = "gpu".into();
        let mut backend = FixtureBackend::new();
        backend.load_gpu_fails = true;
        let control = StreamControl::default();
        match advance(
            &mut run,
            &mut backend,
            &control,
            &mut |_, _| {},
            Some(8),
            50,
        ) {
            RunOutcome::AccelerationFallback { notice } => {
                assert_eq!(notice.requested, "gpu");
                assert_eq!(notice.suggested_backend, "cpu");
                assert_eq!(run.step, RunStep::Load);
            }
            other => panic!("expected acceleration fallback, got {other:?}"),
        }
        // Without applying the alternative the run stays at Load.
        assert!(run.acceleration.is_some());
        run.apply_cpu_fallback(60).unwrap();
        let outcome = advance(
            &mut run,
            &mut backend,
            &control,
            &mut |_, _| {},
            Some(8),
            70,
        );
        assert!(matches!(outcome, RunOutcome::Completed { .. }));
        assert_eq!(run.verification.as_ref().unwrap().backend, "CPU");
        assert_eq!(run.acceleration_history.len(), 1);

        // A GPU probe that silently falls back to CPU is detected too.
        let mut run = fresh_run();
        run.proposal.backend = "gpu".into();
        let mut backend = FixtureBackend::new();
        backend.prompt_backend_override = Some("CPU".into());
        match advance(
            &mut run,
            &mut backend,
            &control,
            &mut |_, _| {},
            Some(8),
            80,
        ) {
            RunOutcome::AccelerationFallback { notice } => {
                assert_eq!(notice.detected, "CPU");
            }
            other => panic!("expected CPU-fallback detection, got {other:?}"),
        }
        run.apply_cpu_fallback(90).unwrap();
        assert!(matches!(
            advance(
                &mut run,
                &mut backend,
                &control,
                &mut |_, _| {},
                Some(8),
                100
            ),
            RunOutcome::Completed { .. }
        ));

        // Rollback after a partial run removes only what the run created.
        let mut partial = fresh_run();
        let mut backend = FixtureBackend::new();
        backend.prompt_fails = true;
        let outcome = advance(
            &mut partial,
            &mut backend,
            &control,
            &mut |_, _| {},
            Some(8),
            110,
        );
        assert!(matches!(outcome, RunOutcome::NeedsAttention { .. }));
        assert!(partial.registered.is_some());
        assert!(partial.downloaded.is_some());
        let before = backend.bindings.len();
        let rolled = rollback(&mut partial, &mut backend, 120);
        match rolled {
            RunOutcome::RolledBack { report } => {
                assert_eq!(
                    report.removed_binding,
                    partial
                        .registered
                        .as_ref()
                        .map(|registered| registered.binding_id.clone())
                );
                assert_eq!(report.removed_downloaded_files.len(), 1);
                assert_eq!(
                    report.kept_files,
                    vec!["pre-existing-library-model".to_string()]
                );
                assert!(report.unloaded);
            }
            other => panic!("expected rollback, got {other:?}"),
        }
        assert_eq!(partial.step, RunStep::RolledBack);
        assert!(partial.handoff.is_none());
        assert_eq!(backend.bindings.len(), before - 1);
        assert!(backend.files.is_empty());
    }

    fn fixture_manifest(run: &BootstrapRun, backend: &FixtureBackend) -> ApprovedManifest {
        let candidate = &run.proposal.candidate;
        ApprovedManifest {
            repo_id: candidate.repo_id.clone(),
            commit: "0123456789abcdef".into(),
            variant: candidate.file.clone(),
            quantization: Some(candidate.quantization.clone()),
            license: Some(candidate.license.clone()),
            files: vec![ManifestFile {
                path: candidate.file.clone(),
                size: backend.model_size,
                sha256: None,
            }],
            projector: None,
            total_bytes: backend.model_size,
            library_id: None,
            receipt_id: None,
        }
    }

    #[test]
    fn manifest_is_persisted_and_a_changed_manifest_is_refused() {
        let mut run = fresh_run();
        let mut backend = FixtureBackend::new();
        backend.model_size = 270;
        let manifest = fixture_manifest(&run, &backend);
        backend.manifest = Some(manifest.clone());
        backend.download_record = (
            vec![run.proposal.candidate.file.clone()],
            vec!["pre-existing-user-file.gguf".into()],
        );
        let tmp = tempfile::tempdir().unwrap();
        let journal = tmp.path().join("run.json");
        let control = StreamControl::default();
        let outcome = advance(&mut run, &mut backend, &control, &mut |_, _| {}, Some(8), 1);
        assert!(matches!(outcome, RunOutcome::Completed { .. }));
        assert_eq!(run.manifest.as_ref().unwrap(), &manifest);
        assert!(run.created_files.contains(&run.proposal.candidate.file));
        assert!(
            run.kept_files
                .contains(&"pre-existing-user-file.gguf".to_string())
        );
        save_run(&journal, &run).unwrap();
        let loaded = load_run(&journal).unwrap().unwrap();
        assert_eq!(loaded.manifest.as_ref().unwrap(), &manifest);
        assert_eq!(loaded.kept_files, run.kept_files);

        let mut mismatched = fixture_manifest(&fresh_run(), &backend);
        mismatched.files[0].path = "different.gguf".into();
        let mut second = FixtureBackend::new();
        second.model_size = 270;
        second.manifest = Some(mismatched);
        let mut mismatch_run = fresh_run();
        mismatch_run.proposal.candidate.file = run.proposal.candidate.file.clone();
        let outcome = advance(
            &mut mismatch_run,
            &mut second,
            &control,
            &mut |_, _| {},
            Some(8),
            2,
        );
        assert!(matches!(
            outcome,
            RunOutcome::NeedsAttention { detail } if detail == "bootstrap.err.manifest_invalid"
        ));
    }

    #[test]
    fn restart_between_load_and_verify_reloads_before_prompting() {
        let mut run = fresh_run();
        let mut backend = FixtureBackend::new();
        backend.model_size = 270;
        let manifest = fixture_manifest(&run, &backend);
        backend.manifest = Some(manifest.clone());
        let control = StreamControl::default();
        assert!(matches!(
            advance(&mut run, &mut backend, &control, &mut |_, _| {}, Some(8), 1),
            RunOutcome::Completed { .. }
        ));
        assert_eq!(backend.load_calls, 1);
        // Rewind the journal to just after Load, as if the app restarted there.
        run.step = RunStep::Verify;
        run.handoff = None;
        run.verification = None;
        run.loaded = Some(LoadedModel {
            handle: "handle-bootstrap".into(),
            backend: "CPU".into(),
            base_url: Some("http://127.0.0.1:1".into()),
        });
        assert!(run.registered.is_some());
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("run.json");
        save_run(&path, &run).unwrap();
        let mut resumed = load_run(&path).unwrap().unwrap();
        let mut restarted = FixtureBackend::new();
        restarted.model_size = 270;
        restarted.manifest = Some(manifest);
        restarted.live = false;
        let outcome = advance(
            &mut resumed,
            &mut restarted,
            &control,
            &mut |_, _| {},
            Some(8),
            2,
        );
        assert!(matches!(outcome, RunOutcome::Completed { .. }));
        assert_eq!(restarted.load_calls, 1);
        assert!(resumed.events.contains(&"reload_after_restart".to_string()));

        // A backend that never reports a live runtime stops after one reload
        // attempt instead of looping forever.
        let mut stuck = FixtureBackend::new();
        stuck.live = false;
        stuck.load_sets_live = false;
        let mut looped = resumed.clone();
        looped.step = RunStep::Verify;
        looped.handoff = None;
        looped.verification = None;
        looped.loaded = Some(LoadedModel {
            handle: "handle-bootstrap".into(),
            backend: "CPU".into(),
            base_url: None,
        });
        let outcome = advance(
            &mut looped,
            &mut stuck,
            &control,
            &mut |_, _| {},
            Some(8),
            3,
        );
        assert!(matches!(
            outcome,
            RunOutcome::NeedsAttention { detail } if detail == "bootstrap.err.not_loaded"
        ));
        assert_eq!(stuck.load_calls, 1);
    }
}
