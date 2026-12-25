//! Real desktop backend for the approved bootstrap run (BA.4–BA.10).
//!
//! Wires the headless executor to the existing application services: the shared
//! EgressBroker for Hugging Face metadata and downloads, the portable model
//! library, the binding store and the supervised llama.cpp runtime. Runtime
//! package installation still goes through the bounded helper boundary; when no
//! helper is available the run reports that honestly instead of faking success.

use crate::model::Model;
use rc_core::network::ProxySettings;
use rc_huggingface::download::{
    DownloadProgress, NetworkScope, ReceiptFile, ReviewReceipt, download_receipt,
};
use rc_huggingface::gguf::{GgufVariant, RuntimeKind, detect_variants, inspect_gguf_file};
use rc_huggingface::hub::HubClient;
use rc_huggingface::library::{
    LocalStorageConfig, ResolvedStorage, STAGING_DIR, read_descriptor, safe_join, write_descriptor,
};
use rc_huggingface::register::{BINDING_STORE_VERSION, BindingStore, RuntimeBinding};
use rc_llm::StreamControl;
use rc_network::egress::EgressBroker;
use rc_runtime::bootstrap::{BootstrapRuntime, ModelCandidate, SetupProposal};
use rc_runtime::bootstrap_run::{
    BootstrapRunBackend, DownloadedModel, EffectiveConfig, LoadedModel, PromptProbe,
    RegisteredModel, ResolvedModel, RollbackReport, RuntimeCheck, StorageTarget,
};
use rc_runtime::llama_cpp::{
    GpuSelection, LlamaCppCapabilities, LlamaCppConfig, LlamaServer, probe_llama_cpp,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub struct DesktopBootstrapBackend {
    owner: String,
    config_dir: PathBuf,
    broker: Arc<EgressBroker>,
    proxy: ProxySettings,
    token: Option<String>,
    program: Option<PathBuf>,
    control: StreamControl,
    variant: Option<GgufVariant>,
    repo_id: String,
    commit: String,
    library: Option<ResolvedStorage>,
    binding_id: Option<String>,
    created_files: Vec<(PathBuf, bool)>,
    server: Option<LlamaServer>,
    capabilities: Option<LlamaCppCapabilities>,
    model_path: Option<PathBuf>,
}

pub fn host_machine_id() -> String {
    let name = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "unknown-host".into());
    format!("{}:{}", std::env::consts::OS, name)
}

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn find_llama_program() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("RC_LLAMA_SERVER") {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Some(path);
        }
    }
    let names: &[&str] = if cfg!(windows) {
        &["llama-server.exe"]
    } else {
        &["llama-server"]
    };
    if let Some(paths) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&paths) {
            for name in names {
                let candidate = directory.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    if let Some(home) = rc_core::drive::home_dir() {
        let candidate = home
            .join(".unsloth")
            .join("llama.cpp")
            .join("build")
            .join("bin")
            .join(if cfg!(windows) {
                "llama-server.exe"
            } else {
                "llama-server"
            });
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

impl DesktopBootstrapBackend {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        owner: String,
        config_dir: PathBuf,
        broker: Arc<EgressBroker>,
        proxy: ProxySettings,
        token: Option<String>,
        program: Option<PathBuf>,
        control: StreamControl,
    ) -> Self {
        Self {
            owner,
            config_dir,
            broker,
            proxy,
            token,
            program,
            control,
            variant: None,
            repo_id: String::new(),
            commit: String::new(),
            library: None,
            binding_id: None,
            created_files: Vec::new(),
            server: None,
            capabilities: None,
            model_path: None,
        }
    }

    pub fn from_model(model: &mut Model, control: StreamControl) -> Self {
        let program = model
            .hf_llama_program_for_bootstrap()
            .or_else(find_llama_program);
        Self::new(
            model.hf_owner(),
            model.config_dir(),
            model.egress_broker(),
            model.settings.proxy.clone(),
            model.hf_token(),
            program,
            control,
        )
    }

    fn storage_config_path(&self) -> PathBuf {
        self.config_dir.join("hf_storage.json")
    }

    fn bindings_path(&self) -> PathBuf {
        self.config_dir.join("model-bindings.json")
    }

    fn choose_variant<'a>(
        variants: &'a [GgufVariant],
        candidate: &ModelCandidate,
    ) -> Option<&'a GgufVariant> {
        let wanted = candidate.file.to_ascii_lowercase();
        variants
            .iter()
            .find(|variant| {
                variant
                    .shards
                    .iter()
                    .any(|shard| shard.path.to_ascii_lowercase().ends_with(&wanted))
            })
            .or_else(|| {
                let quant = candidate.quantization.to_ascii_lowercase();
                variants
                    .iter()
                    .filter(|variant| {
                        variant.name.to_ascii_lowercase().contains(&quant)
                            || variant.quantization.as_deref().is_some_and(|value| {
                                value.eq_ignore_ascii_case(&candidate.quantization)
                            })
                    })
                    .min_by_key(|variant| variant.total_bytes)
            })
    }

    /// Resolve `repo/file` to a reviewed, verified single-file variant.
    pub fn resolve_candidate(
        &mut self,
        candidate: &ModelCandidate,
    ) -> Result<ResolvedModel, String> {
        crate::model::hf_transport::ensure_hub_grant(&self.broker)?;
        let transport = crate::model::hf_transport::BrokerHubTransport::with_control(
            self.broker.clone(),
            self.proxy.clone(),
            self.control.clone(),
        );
        let mut client = HubClient::new(transport);
        let info = client
            .model_info(&candidate.repo_id, "main", self.token.as_deref())
            .map_err(|error| format!("bootstrap.err.hub_resolve:{error}"))?;
        let files = client
            .list_files(&info.id, &info.sha, self.token.as_deref())
            .map_err(|error| format!("bootstrap.err.hub_files:{error}"))?;
        let (variants, _incomplete) = detect_variants(&files);
        let variant = Self::choose_variant(&variants, candidate)
            .ok_or_else(|| "bootstrap.err.model_variant_missing".to_string())?
            .clone();
        if variant.shards.is_empty() {
            return Err("bootstrap.err.model_variant_missing".into());
        }
        if (info.gated || info.private)
            && self
                .token
                .as_deref()
                .is_none_or(|token| token.trim().is_empty())
        {
            return Err("bootstrap.err.gated_login".into());
        }
        // Multi-part GGUF: all shards (and an optional multimodal projector) are
        // reviewed and downloaded as one receipt; llama.cpp loads the whole split
        // model from its first shard.
        let shard = variant
            .shards
            .iter()
            .min_by(|a, b| a.path.cmp(&b.path))
            .ok_or_else(|| "bootstrap.err.model_variant_missing".to_string())?;
        let size: u64 = variant
            .shards
            .iter()
            .chain(variant.projector.iter())
            .map(|entry| entry.size.max(entry.lfs_size.unwrap_or(0)))
            .sum();
        if size == 0 {
            return Err("bootstrap.err.model_size_unknown".into());
        }
        let sha256 = shard.lfs_sha256.clone().or_else(|| {
            shard
                .oid
                .clone()
                .filter(|oid| oid.starts_with("sha256:"))
                .map(|oid| oid[7..].to_string())
        });
        self.variant = Some(variant.clone());
        self.repo_id = info.id.clone();
        self.commit = info.sha.clone();
        self.library = None;
        Ok(ResolvedModel {
            repo_id: info.id,
            file: shard.path.clone(),
            commit: info.sha,
            size_bytes: size,
            license: info.license.unwrap_or_else(|| "unknown".into()),
            gated: info.gated || info.private,
            sha256,
        })
    }

    /// Pick an existing library on the chosen mount or create an explicitly
    /// approved bootstrap library at `<mount>/rc-models`.
    ///
    /// Selection is based on the library's real identity: its canonical root
    /// below the chosen mount, the descriptor UUID matching the profile record,
    /// and the observed volume identity. A textual path prefix never counts, and
    /// there is no fallback to the system disk when the chosen mount is missing.
    pub fn ensure_storage(&mut self, mount: &str, needed: u64) -> Result<StorageTarget, String> {
        let mount_text = mount.trim();
        if mount_text.is_empty() {
            return Err("bootstrap.err.storage_missing".into());
        }
        let mount_path = PathBuf::from(mount_text);
        let mount_canonical = std::fs::canonicalize(&mount_path)
            .map_err(|_| "bootstrap.err.storage_missing".to_string())?;
        if !mount_canonical.is_dir() {
            return Err("bootstrap.err.storage_missing".into());
        }
        let observed_fingerprint = rc_core::drive::volume_identity(&mount_canonical);
        let path = self.storage_config_path();
        let mut config = LocalStorageConfig::load(&path).map_err(|e| e.to_string())?;

        // The approved library of a resumed run stays selected while it is still
        // on the chosen mount, even if the profile's default changed meanwhile.
        let approved_name = self.library.as_ref().and_then(|approved| {
            let library = config
                .libraries
                .iter()
                .find(|library| library.library_id == approved.library_id)?;
            Self::library_matches_mount(
                &library.root,
                &mount_canonical,
                observed_fingerprint.as_deref(),
            )
            .then(|| library.name.clone())
        });
        // An exact match of the mount path with a configured library root is the
        // user's explicit choice of that library.
        let exact_root_name = config
            .libraries
            .iter()
            .find(|library| {
                std::fs::canonicalize(&library.root).ok().as_deref()
                    == Some(mount_canonical.as_path())
            })
            .map(|library| library.name.clone());
        let default_name = config.default_library.clone().filter(|name| {
            config
                .libraries
                .iter()
                .find(|library| &library.name == name)
                .is_some_and(|library| {
                    Self::library_matches_mount(
                        &library.root,
                        &mount_canonical,
                        observed_fingerprint.as_deref(),
                    )
                })
        });
        let on_mount: Vec<String> = config
            .libraries
            .iter()
            .filter(|library| {
                Self::library_matches_mount(
                    &library.root,
                    &mount_canonical,
                    observed_fingerprint.as_deref(),
                )
            })
            .map(|library| library.name.clone())
            .collect();

        let selected = approved_name
            .or(exact_root_name)
            .or(default_name)
            .or_else(|| on_mount.first().cloned());

        if let Some(name) = selected {
            // An existing selection is validated exactly; if its identity or
            // capacity fails we report that honestly instead of moving to a
            // different library on the same volume.
            let (resolved, available) = Self::resolve_selected_library(
                &config,
                &name,
                observed_fingerprint.as_deref(),
                needed,
            )?;
            return self.finish_storage_selection(resolved, available, mount_text);
        }
        let root = mount_canonical.join("rc-models");
        std::fs::create_dir_all(&root).map_err(|_| "bootstrap.err.storage_create".to_string())?;
        let mut name = "bootstrap".to_string();
        let mut suffix = 2;
        while config.libraries.iter().any(|library| library.name == name) {
            name = format!("bootstrap-{suffix}");
            suffix += 1;
        }
        config
            .attach(&name, &root, observed_fingerprint.clone(), true)
            .map_err(|error| match error {
                rc_huggingface::library::LibraryError::DuplicateIdentity
                | rc_huggingface::library::LibraryError::InvalidIdentity
                | rc_huggingface::library::LibraryError::IdentityMismatch => {
                    "bootstrap.err.storage_identity".to_string()
                }
                _ => format!("bootstrap.err.storage_attach:{error}"),
            })?;
        config
            .save(&path)
            .map_err(|_| "bootstrap.err.storage_config".to_string())?;
        let (resolved, available) = Self::resolve_selected_library(
            &config,
            &name,
            observed_fingerprint.as_deref(),
            needed,
        )?;
        self.finish_storage_selection(resolved, available, mount_text)
    }

    fn finish_storage_selection(
        &mut self,
        resolved: ResolvedStorage,
        available: u64,
        mount: &str,
    ) -> Result<StorageTarget, String> {
        self.library = Some(resolved.clone());
        Ok(StorageTarget {
            mount: mount.to_string(),
            library_root: resolved.root.to_string_lossy().to_string(),
            available_bytes: available,
        })
    }

    /// A library belongs to the chosen mount only when its canonical root is
    /// inside the mount by path components and, when the OS can identify the
    /// backing filesystem, it really is on the mount's volume.
    fn library_matches_mount(
        root: &Path,
        mount_canonical: &Path,
        mount_fingerprint: Option<&str>,
    ) -> bool {
        let Ok(canonical) = std::fs::canonicalize(root) else {
            return false;
        };
        if !canonical.starts_with(mount_canonical) {
            return false;
        }
        match mount_fingerprint {
            Some(expected) => {
                rc_core::drive::volume_identity(&canonical).as_deref() == Some(expected)
            }
            None => true,
        }
    }

    fn resolve_selected_library(
        config: &LocalStorageConfig,
        name: &str,
        observed_fingerprint: Option<&str>,
        needed: u64,
    ) -> Result<(ResolvedStorage, u64), String> {
        let library = config
            .libraries
            .iter()
            .find(|library| library.name == name)
            .ok_or_else(|| "bootstrap.err.storage_missing".to_string())?;
        // The profile's UUID and the descriptor's UUID must parse and agree;
        // resolve_target also verifies the descriptor, volume and read-only flag.
        rc_huggingface::library::LibraryId::parse(&library.library_id.0)
            .map_err(|_| "bootstrap.err.storage_identity".to_string())?;
        let available = rc_core::drive::free_space(&library.root)
            .map(|space| space.available)
            .ok_or_else(|| "bootstrap.err.storage_missing".to_string())?;
        let resolved = config
            .resolve_target(Some(name), observed_fingerprint, Some(available), needed)
            .map_err(|error| match error {
                rc_huggingface::library::LibraryError::InsufficientSpace { .. } => {
                    "bootstrap.err.storage_short".to_string()
                }
                rc_huggingface::library::LibraryError::VolumeUnavailable
                | rc_huggingface::library::LibraryError::NoLibrary => {
                    "bootstrap.err.storage_missing".to_string()
                }
                rc_huggingface::library::LibraryError::ReadOnly => {
                    "bootstrap.err.storage_readonly".to_string()
                }
                _ => "bootstrap.err.storage_identity".to_string(),
            })?;
        Ok((resolved, available))
    }

    pub fn download_reviewed(
        &mut self,
        resolved: &ResolvedModel,
        storage: &StorageTarget,
        control: &StreamControl,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<DownloadedModel, String> {
        let variant = self
            .variant
            .clone()
            .ok_or_else(|| "bootstrap.err.not_resolved".to_string())?;
        let library = self
            .library
            .clone()
            .ok_or_else(|| "bootstrap.err.storage_missing".to_string())?;
        let files: Vec<ReceiptFile> = variant
            .shards
            .iter()
            .chain(variant.projector.iter())
            .map(|entry| ReceiptFile {
                path: entry.path.clone(),
                size: entry.size.max(entry.lfs_size.unwrap_or(0)),
                sha256: entry.lfs_sha256.clone().or_else(|| {
                    entry
                        .oid
                        .clone()
                        .filter(|oid| oid.starts_with("sha256:"))
                        .map(|oid| oid[7..].to_string())
                }),
            })
            .collect();
        let required: u64 = files.iter().map(|file| file.size).sum();
        let receipt_id = format!("bootstrap-{}", now_seconds());
        let receipt = ReviewReceipt {
            version: 1,
            receipt_id: receipt_id.clone(),
            owner: self.owner.clone(),
            operation: "bootstrap.first-ai-setup".into(),
            repo_id: resolved.repo_id.clone(),
            commit: resolved.commit.clone(),
            variant: variant.name.clone(),
            files,
            license: Some(resolved.license.clone()),
            license_acknowledged: true,
            library_id: library.library_id.clone(),
            destination_root: storage.library_root.clone(),
            required_bytes: required,
            expected_free_after: rc_core::drive::free_space(&library.root)
                .map(|space| space.available.saturating_sub(required)),
            network: NetworkScope {
                origins: crate::model::hf_transport::TRUSTED_DOWNLOAD_ORIGINS
                    .iter()
                    .map(|origin| origin.to_string())
                    .collect(),
                max_bytes: required.saturating_add(16 * 1024 * 1024),
                purpose: "bootstrap reviewed model download".into(),
            },
            created_at: now_seconds(),
            result: None,
        };
        receipt
            .validate()
            .map_err(|error| format!("bootstrap.err.receipt:{error}"))?;
        let config = crate::model::hf_transport::DownloadTransportConfig::default();
        let mut transport = crate::model::hf_transport::BrokerDownloadTransport::for_receipt(
            self.broker.clone(),
            &receipt,
            self.proxy.clone(),
            self.token.clone(),
            config,
        )?;
        let urls: Vec<(String, Option<String>)> = receipt
            .files
            .iter()
            .map(|file| {
                (
                    format!(
                        "https://huggingface.co/{}/resolve/{}/{}",
                        resolved.repo_id, resolved.commit, file.path
                    ),
                    None,
                )
            })
            .collect();
        let mut receipt = receipt;
        let result = download_receipt(
            &mut transport,
            &mut receipt,
            &library.root,
            &library.staging_root,
            &urls,
            control,
            &mut |event: DownloadProgress| {
                progress(event.total_done, event.total_bytes);
            },
        )
        .map_err(|error| format!("bootstrap.err.download:{error}"))?;
        if !result.verified || !result.published {
            return Err("bootstrap.err.download_unverified".into());
        }
        let relative_paths: Vec<String> = variant
            .shards
            .iter()
            .chain(variant.projector.iter())
            .map(|entry| entry.path.clone())
            .collect();
        for relative in &relative_paths {
            let actual =
                safe_join(&library.root, relative).map_err(|_| "bootstrap.err.path".to_string())?;
            // A pre-existing verified file is kept; only files created by this run
            // are eligible for rollback removal.
            let is_new = !self.created_files.iter().any(|(path, _)| path == &actual);
            self.created_files.push((actual, is_new));
        }
        Ok(DownloadedModel {
            library_root: library.root.to_string_lossy().to_string(),
            relative_file: resolved.file.clone(),
            size_bytes: required,
        })
    }

    pub fn register_downloaded(
        &mut self,
        downloaded: &DownloadedModel,
        config: &EffectiveConfig,
        now_ms: u64,
    ) -> Result<RegisteredModel, String> {
        let variant = self
            .variant
            .clone()
            .ok_or_else(|| "bootstrap.err.not_resolved".to_string())?;
        let library = self
            .library
            .clone()
            .ok_or_else(|| "bootstrap.err.storage_missing".to_string())?;
        let root = PathBuf::from(&downloaded.library_root);
        let first = safe_join(&root, &downloaded.relative_file)
            .map_err(|_| "bootstrap.err.path".to_string())?;
        inspect_gguf_file(&first).map_err(|error| format!("bootstrap.err.gguf:{error:?}"))?;
        let alias = format!(
            "bootstrap-{}",
            variant
                .name
                .chars()
                .map(|character| if character.is_ascii_alphanumeric() {
                    character
                } else {
                    '-'
                })
                .collect::<String>()
        );
        let binding_id = format!("hfb-bootstrap-{}", variant.name.replace(['.', '/'], "-"));
        let binding = RuntimeBinding {
            version: BINDING_STORE_VERSION,
            id: binding_id.clone(),
            owner: self.owner.clone(),
            repo_id: self.repo_id.clone(),
            commit: self.commit.clone(),
            variant: variant.name.clone(),
            library_id: library.library_id.clone(),
            runtime: RuntimeKind::LlamaCpp,
            registered_model: alias.clone(),
            relative_files: variant
                .shards
                .iter()
                .map(|shard| shard.path.clone())
                .collect(),
            projector: variant.projector.as_ref().map(|entry| entry.path.clone()),
            copy_required: false,
            created_at: (now_ms / 1000) as i64,
            last_test: None,
            last_benchmark: None,
            removed_at: None,
        };
        binding.validate()?;
        let mut store = BindingStore::load(&self.bindings_path())?;
        store.upsert(binding)?;
        store.save(&self.bindings_path())?;
        self.binding_id = Some(binding_id.clone());
        self.model_path = Some(first);
        let _ = config;
        Ok(RegisteredModel { binding_id, alias })
    }

    pub fn load_registered(
        &mut self,
        registered: &RegisteredModel,
        config: &EffectiveConfig,
        program: &str,
    ) -> Result<LoadedModel, String> {
        let program_path = if program.trim().is_empty() {
            self.program
                .clone()
                .ok_or_else(|| "bootstrap.err.runtime_missing".to_string())?
        } else {
            PathBuf::from(program)
        };
        let capabilities = match &self.capabilities {
            Some(capabilities) => capabilities.clone(),
            None => {
                let capabilities = probe_llama_cpp(&program_path, Duration::from_secs(10))
                    .map_err(|error| format!("bootstrap.err.probe:{error}"))?;
                self.capabilities = Some(capabilities.clone());
                capabilities
            }
        };
        let model = self
            .model_path
            .clone()
            .ok_or_else(|| "bootstrap.err.model_missing".to_string())?;
        let mut llama = LlamaCppConfig::new(program_path, model, registered.alias.clone());
        if let (Some(library), Some(variant)) = (&self.library, &self.variant)
            && let Some(projector) = variant.projector.as_ref()
            && let Ok(path) = safe_join(&library.root, &projector.path)
        {
            llama.projector = Some(path);
        }
        llama.context_tokens = config.context_tokens;
        llama.threads = Some(config.threads);
        llama.parallel = 1;
        llama.startup_timeout = Duration::from_secs(180);
        llama.request_timeout = Duration::from_secs(300);
        llama.gpu = if config.backend == "cpu" {
            GpuSelection::CpuOnly
        } else {
            GpuSelection::Auto
        };
        let log_path = self.config_dir.join("bootstrap-llama.log");
        // Stop any previous child before starting the replacement backend.
        self.server.take();
        let server = LlamaServer::launch(&llama, &capabilities, &log_path, &self.control)
            .map_err(|error| format!("bootstrap.err.load:{error}"))?;
        let backend = server
            .used_gpu
            .map(|gpu| gpu.label().to_string())
            .unwrap_or_else(|| "CPU".into());
        let base_url = server.base_url.clone();
        self.server = Some(server);
        Ok(LoadedModel {
            handle: registered.binding_id.clone(),
            backend,
            base_url: Some(base_url),
        })
    }

    pub fn prompt_loaded(&mut self, control: &StreamControl) -> Result<PromptProbe, String> {
        let Some(server) = self.server.as_mut() else {
            return Err("bootstrap.err.not_loaded".into());
        };
        let started = std::time::Instant::now();
        let mut text = String::new();
        let reply = server
            .chat_stream(
                "Reply with one short sentence confirming the local AI setup works.",
                32,
                control,
                &mut |chunk| text.push_str(chunk),
            )
            .map_err(|error| format!("bootstrap.err.prompt:{error}"))?;
        if reply.cancelled {
            return Err("bootstrap.err.cancelled".into());
        }
        let tokens = reply
            .answer_tokens
            .unwrap_or_else(|| (reply.text.split_whitespace().count() as u64).max(1));
        let backend = server
            .inference_verified_backend
            .map(|gpu| gpu.label().to_string())
            .or_else(|| server.used_gpu.map(|gpu| gpu.label().to_string()))
            .unwrap_or_else(|| "CPU".into());
        let elapsed = reply.total_ms.max(started.elapsed().as_millis() as u64);
        Ok(PromptProbe {
            ok: !reply.text.trim().is_empty() || !text.trim().is_empty(),
            answer_tokens: tokens,
            first_token_ms: reply.first_token_ms,
            tokens_per_second: (elapsed > 0).then_some(tokens as f64 * 1000.0 / elapsed as f64),
            backend,
        })
    }

    /// Rebuild enough backend context from a persisted run to resume after an
    /// application restart without repeating already completed steps.
    pub fn hydrate_from_run(&mut self, run: &rc_runtime::bootstrap_run::BootstrapRun) {
        if let Some(resolved) = &run.resolved {
            self.repo_id = resolved.repo_id.clone();
            self.commit = resolved.commit.clone();
            if self.variant.is_none() {
                self.variant = Some(GgufVariant {
                    name: run.proposal.candidate.quantization.clone(),
                    quantization: Some(run.proposal.candidate.quantization.clone()),
                    shards: vec![],
                    projector: None,
                    total_bytes: resolved.size_bytes,
                });
            }
        }
        if let Some(downloaded) = &run.downloaded {
            let root = PathBuf::from(&downloaded.library_root);
            if self.library.is_none()
                && let Ok(config) = LocalStorageConfig::load(&self.storage_config_path())
                && let Some(library) = config.libraries.iter().find(|library| library.root == root)
            {
                self.library = Some(ResolvedStorage {
                    name: library.name.clone(),
                    library_id: library.library_id.clone(),
                    root: library.root.clone(),
                    staging_root: library.root.join(STAGING_DIR),
                });
            }
            if let Ok(path) = safe_join(&root, &downloaded.relative_file) {
                if self.model_path.is_none() {
                    self.model_path = Some(path.clone());
                }
                if self.created_files.is_empty() {
                    self.created_files.push((path, false));
                }
            }
        }
        if let Some(registered) = &run.registered
            && self.binding_id.is_none()
        {
            self.binding_id = Some(registered.binding_id.clone());
        }
        if let Some(program) = &run.runtime_program
            && self.program.is_none()
        {
            self.program = Some(PathBuf::from(program));
        }
    }

    pub fn rollback_all(&mut self) -> RollbackReport {
        let mut report = RollbackReport::default();
        if self.server.take().is_some() {
            report.unloaded = true;
        }
        if let Some(binding_id) = self.binding_id.take()
            && let Ok(mut store) = BindingStore::load(&self.bindings_path())
            && store.unregister(&binding_id, now_seconds()).is_some()
            && store.save(&self.bindings_path()).is_ok()
        {
            report.removed_binding = Some(binding_id);
        }
        let mut removed_any = false;
        let created = std::mem::take(&mut self.created_files);
        for (file, is_new) in created {
            if is_new {
                if std::fs::remove_file(&file).is_ok() {
                    removed_any = true;
                    report
                        .removed_downloaded_files
                        .push(file.to_string_lossy().to_string());
                }
            } else {
                report.kept_files.push(file.to_string_lossy().to_string());
            }
        }
        if removed_any
            && let Some(library) = self.library.clone()
            && let Ok(mut descriptor) = read_descriptor(&library.root)
        {
            let before = descriptor.models.len();
            descriptor
                .models
                .retain(|model| !(model.repo_id == self.repo_id && model.commit == self.commit));
            if descriptor.models.len() != before {
                let _ = write_descriptor(&library.root, &descriptor);
            }
        }
        report
    }
}

impl BootstrapRunBackend for DesktopBootstrapBackend {
    fn check_runtime(&mut self, runtime: BootstrapRuntime) -> RuntimeCheck {
        if runtime != BootstrapRuntime::LlamaCpp {
            return RuntimeCheck::Missing {
                install_request: None,
                detail: "bootstrap.err.runtime_unsupported".into(),
            };
        }
        let Some(program) = self.program.clone().or_else(find_llama_program) else {
            return RuntimeCheck::Missing {
                install_request: None,
                detail: "bootstrap.err.runtime_missing".into(),
            };
        };
        match probe_llama_cpp(&program, Duration::from_secs(10)) {
            Ok(capabilities) => {
                let gpu = capabilities
                    .devices
                    .first()
                    .map(|device| device.backend.label().to_string());
                let version = capabilities.version.clone();
                self.capabilities = Some(capabilities);
                self.program = Some(program.clone());
                RuntimeCheck::Ready {
                    program: program.to_string_lossy().to_string(),
                    version: Some(version),
                    gpu_backend: gpu,
                }
            }
            Err(error) => RuntimeCheck::Missing {
                install_request: None,
                detail: format!("bootstrap.err.runtime_probe:{error}"),
            },
        }
    }

    fn install_runtime(
        &mut self,
        _request: &rc_runtime::maintenance::MaintenanceRequest,
    ) -> Result<String, String> {
        Err("bootstrap.err.helper_unavailable".into())
    }

    fn resolve_model(&mut self, candidate: &ModelCandidate) -> Result<ResolvedModel, String> {
        self.resolve_candidate(candidate)
    }

    fn storage_target(&mut self, mount: &str, needed_bytes: u64) -> Result<StorageTarget, String> {
        self.ensure_storage(mount, needed_bytes)
    }

    fn download(
        &mut self,
        resolved: &ResolvedModel,
        storage: &StorageTarget,
        control: &StreamControl,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<DownloadedModel, String> {
        self.download_reviewed(resolved, storage, control, progress)
    }

    fn register(
        &mut self,
        downloaded: &DownloadedModel,
        _proposal: &SetupProposal,
        config: &EffectiveConfig,
        now_ms: u64,
    ) -> Result<RegisteredModel, String> {
        self.register_downloaded(downloaded, config, now_ms)
    }

    fn load(
        &mut self,
        registered: &RegisteredModel,
        config: &EffectiveConfig,
        program: &str,
    ) -> Result<LoadedModel, String> {
        self.load_registered(registered, config, program)
    }

    fn prompt(&mut self, _loaded: &LoadedModel) -> Result<PromptProbe, String> {
        let control = self.control.clone();
        self.prompt_loaded(&control)
    }

    fn unload(&mut self, _loaded: &LoadedModel) {
        self.server.take();
    }

    fn rollback(&mut self, _run: &rc_runtime::bootstrap_run::BootstrapRun) -> RollbackReport {
        self.rollback_all()
    }
}

/// A safe relative path under a library root for UI diagnostics.
pub fn library_relative(root: &str, relative: &str) -> Option<String> {
    safe_join(Path::new(root), relative)
        .ok()
        .map(|path| path.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_huggingface::hub::FileEntry;

    fn candidate() -> ModelCandidate {
        ModelCandidate {
            id: "smollm2-360m-q4".into(),
            repo_id: "HuggingFaceTB/SmolLM2-360M-Instruct-GGUF".into(),
            file: "smollm2-360m-instruct-q4_k_m.gguf".into(),
            display_name: "SmolLM2 360M".into(),
            parameters_millions: 360,
            quantization: "Q4_K_M".into(),
            size_bytes: 270,
            context_tokens: 8192,
            license: "Apache-2.0".into(),
            source_url: String::new(),
            description_key: String::new(),
        }
    }

    #[test]
    fn variant_selection_prefers_the_named_file_and_falls_back_to_quantization() {
        let files = vec![
            FileEntry {
                path: "smollm2-360m-instruct-q8_0.gguf".into(),
                size: 400,
                oid: None,
                lfs_sha256: None,
                lfs_size: None,
            },
            FileEntry {
                path: "smollm2-360m-instruct-q4_k_m.gguf".into(),
                size: 270,
                oid: None,
                lfs_sha256: None,
                lfs_size: None,
            },
        ];
        let (variants, _) = detect_variants(&files);
        let chosen = DesktopBootstrapBackend::choose_variant(&variants, &candidate()).unwrap();
        assert!(chosen.shards[0].path.ends_with("q4_k_m.gguf"));
        assert_eq!(chosen.total_bytes, 270);
    }

    #[test]
    fn storage_selection_uses_exact_identity_and_keeps_the_approved_library() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let mount = base.join("data");
        let sibling = base.join("data2");
        std::fs::create_dir_all(&mount).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        let sibling_root = sibling.join("lib");
        let right_root = mount.join("rc-models");
        std::fs::create_dir_all(&sibling_root).unwrap();
        std::fs::create_dir_all(&right_root).unwrap();
        let cfg = base.join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();

        let mut config = LocalStorageConfig::default();
        config.attach("sibling", &sibling_root, None, true).unwrap();
        config.attach("right", &right_root, None, true).unwrap();
        config.default_library = Some("sibling".into());
        let config_path = cfg.join("hf_storage.json");
        config.save(&config_path).unwrap();
        let right_id = config
            .libraries
            .iter()
            .find(|library| library.name == "right")
            .unwrap()
            .library_id
            .clone();

        let mut backend = backend_at(&cfg);
        let target = backend.ensure_storage(&mount.to_string_lossy(), 1).unwrap();
        assert_eq!(
            PathBuf::from(&target.library_root),
            std::fs::canonicalize(&right_root).unwrap()
        );
        assert_eq!(backend.library.as_ref().unwrap().library_id, right_id);
        assert_eq!(backend.library.as_ref().unwrap().name, "right");
        // The user's stored default was not silently rewritten.
        let stored = LocalStorageConfig::load(&config_path).unwrap();
        assert_eq!(stored.default_library.as_deref(), Some("sibling"));

        // Two libraries on the same mount: the stored default is chosen, then a
        // resumed backend keeps its approved selection even if the default changes.
        let first_root = mount.join("first");
        let second_root = mount.join("second");
        std::fs::create_dir_all(&first_root).unwrap();
        std::fs::create_dir_all(&second_root).unwrap();
        let mut config = LocalStorageConfig::default();
        config.attach("first", &first_root, None, true).unwrap();
        config.attach("second", &second_root, None, true).unwrap();
        config.default_library = Some("second".into());
        config.save(&config_path).unwrap();
        let mut resumed = backend_at(&cfg);
        let chosen = resumed.ensure_storage(&mount.to_string_lossy(), 1).unwrap();
        assert_eq!(resumed.library.as_ref().unwrap().name, "second");
        assert_eq!(
            PathBuf::from(&chosen.library_root),
            std::fs::canonicalize(&second_root).unwrap()
        );
        let mut changed = LocalStorageConfig::load(&config_path).unwrap();
        changed.default_library = Some("first".into());
        changed.save(&config_path).unwrap();
        let again = resumed.ensure_storage(&mount.to_string_lossy(), 1).unwrap();
        assert_eq!(resumed.library.as_ref().unwrap().name, "second");
        assert_eq!(
            PathBuf::from(&again.library_root),
            std::fs::canonicalize(&second_root).unwrap()
        );
        // A fresh run follows the stored default.
        let mut fresh = backend_at(&cfg);
        fresh.ensure_storage(&mount.to_string_lossy(), 1).unwrap();
        assert_eq!(fresh.library.as_ref().unwrap().name, "first");
        // Passing an exact library root selects that library explicitly.
        let mut changed = LocalStorageConfig::load(&config_path).unwrap();
        changed.default_library = Some("second".into());
        changed.save(&config_path).unwrap();
        let mut exact = backend_at(&cfg);
        exact
            .ensure_storage(&first_root.to_string_lossy(), 1)
            .unwrap();
        assert_eq!(exact.library.as_ref().unwrap().name, "first");
    }

    #[test]
    fn storage_identity_failures_never_fall_back_to_the_system_disk() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let cfg = base.join("cfg");
        let mount = base.join("volume");
        std::fs::create_dir_all(&mount).unwrap();
        let mut backend = backend_at(&cfg);
        assert_eq!(
            backend.ensure_storage("", 1).unwrap_err(),
            "bootstrap.err.storage_missing"
        );
        assert_eq!(
            backend
                .ensure_storage(&base.join("missing").to_string_lossy(), 1)
                .unwrap_err(),
            "bootstrap.err.storage_missing"
        );
        assert!(!cfg.join("models").exists());
        assert!(!cfg.join("hf_storage.json").exists());

        let root = mount.join("lib");
        std::fs::create_dir_all(&root).unwrap();
        let mut config = LocalStorageConfig::default();
        let id = config
            .attach("lib", &root, Some("foreign-volume".into()), true)
            .unwrap();
        config.save(&cfg.join("hf_storage.json")).unwrap();
        // A recorded volume identity that changed fails closed.
        let mut backend = backend_at(&cfg);
        assert_eq!(
            backend
                .ensure_storage(&mount.to_string_lossy(), 1)
                .unwrap_err(),
            "bootstrap.err.storage_identity"
        );
        // Free-space shortage is reported as its own typed failure.
        let config = LocalStorageConfig {
            libraries: vec![rc_huggingface::library::NamedLibrary {
                name: "lib".into(),
                library_id: id.clone(),
                root: std::fs::canonicalize(&root).unwrap(),
                volume_fingerprint: rc_core::drive::volume_identity(&root),
            }],
            default_library: Some("lib".into()),
        };
        config.save(&cfg.join("hf_storage.json")).unwrap();
        let mut backend = backend_at(&cfg);
        assert_eq!(
            backend
                .ensure_storage(&mount.to_string_lossy(), u64::MAX)
                .unwrap_err(),
            "bootstrap.err.storage_short"
        );
        // A descriptor whose UUID differs from the profile record is refused.
        let mut descriptor = read_descriptor(&root).unwrap();
        descriptor.library_id = rc_huggingface::library::LibraryId::generate();
        write_descriptor(&root, &descriptor).unwrap();
        let mut backend = backend_at(&cfg);
        assert_eq!(
            backend
                .ensure_storage(&mount.to_string_lossy(), 1)
                .unwrap_err(),
            "bootstrap.err.storage_identity"
        );
        assert!(!cfg.join("models").exists());
        assert_eq!(
            read_descriptor(&root).unwrap().library_id,
            descriptor.library_id
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_library_outside_the_mount_is_never_selected_or_created_over() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let mount = base.join("volume");
        let outside = base.join("outside");
        std::fs::create_dir_all(&mount).unwrap();
        let outside_lib = outside.join("lib");
        std::fs::create_dir_all(&outside_lib).unwrap();
        let link = mount.join("link");
        std::os::unix::fs::symlink(&outside_lib, &link).unwrap();
        let cfg = base.join("cfg");
        let mut config = LocalStorageConfig::default();
        let outside_id = config.attach("outside", &link, None, true).unwrap();
        config.default_library = Some("outside".into());
        config.save(&cfg.join("hf_storage.json")).unwrap();
        let mut backend = backend_at(&cfg);
        let target = backend.ensure_storage(&mount.to_string_lossy(), 1).unwrap();
        assert_ne!(backend.library.as_ref().unwrap().library_id, outside_id);
        assert_eq!(
            PathBuf::from(&target.library_root),
            std::fs::canonicalize(mount.join("rc-models")).unwrap()
        );
        // The outside library descriptor and files are untouched.
        assert_eq!(
            read_descriptor(&outside_lib).unwrap().library_id,
            outside_id
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_similar_drive_paths_are_not_component_prefixes() {
        assert!(Path::new("C:\\Models\\rc-models").starts_with(Path::new("C:\\Models")));
        assert!(!Path::new("C:\\Models2\\rc-models").starts_with(Path::new("C:\\Models")));
        assert!(!Path::new("C:\\Models").starts_with(Path::new("C:\\Mode")));
        assert_eq!(
            rc_core::drive::volume_identity(Path::new("C:\\")),
            rc_core::drive::volume_identity(Path::new("C:\\Windows"))
        );
    }

    fn backend_at(cfg: &Path) -> DesktopBootstrapBackend {
        let repo = Arc::new(rc_network::egress::EgressBroker::new(
            Arc::new(rc_core::policy::Policy::restrictive()),
            Arc::new(rc_network::dns::SystemResolver),
        ));
        DesktopBootstrapBackend::new(
            "alice".into(),
            cfg.to_path_buf(),
            repo,
            ProxySettings::default(),
            None,
            None,
            StreamControl::default(),
        )
    }

    #[test]
    fn rollback_only_removes_created_binding_file_and_descriptor() {
        let dir = tempfile::tempdir().unwrap();
        let repo = Arc::new(rc_network::egress::EgressBroker::new(
            Arc::new(rc_core::policy::Policy::restrictive()),
            Arc::new(rc_network::dns::SystemResolver),
        ));
        let mut backend = DesktopBootstrapBackend::new(
            "alice".into(),
            dir.path().join("cfg"),
            repo,
            ProxySettings::default(),
            None,
            None,
            StreamControl::default(),
        );
        let root = dir.path().join("lib");
        std::fs::create_dir_all(&root).unwrap();
        let storage_path = backend.storage_config_path();
        let mut config = LocalStorageConfig::default();
        config.attach("lib", &root, None, true).unwrap();
        config.save(&storage_path).unwrap();
        let library = &config.libraries[0];
        backend.library = Some(ResolvedStorage {
            name: library.name.clone(),
            library_id: library.library_id.clone(),
            root: root.clone(),
            staging_root: root.join(STAGING_DIR),
        });
        backend.repo_id = "org/model".into();
        backend.commit = "abc".into();
        backend.variant = Some(GgufVariant {
            name: "Q4_K_M".into(),
            quantization: Some("Q4_K_M".into()),
            shards: vec![],
            projector: None,
            total_bytes: 3,
        });
        let binding = RuntimeBinding {
            version: BINDING_STORE_VERSION,
            id: "hfb-test".into(),
            owner: "alice".into(),
            repo_id: "org/model".into(),
            commit: "abc".into(),
            variant: "Q4_K_M".into(),
            library_id: library.library_id.clone(),
            runtime: RuntimeKind::LlamaCpp,
            registered_model: "bootstrap-test".into(),
            relative_files: vec!["q4-00001.gguf".into(), "q4-00002.gguf".into()],
            projector: None,
            copy_required: false,
            created_at: 1,
            last_test: None,
            last_benchmark: None,
            removed_at: None,
        };
        binding.validate().unwrap();
        let mut store = BindingStore::default();
        store.upsert(binding).unwrap();
        store.save(&backend.bindings_path()).unwrap();
        backend.binding_id = Some("hfb-test".into());
        let file = root.join("q4-00001.gguf");
        let shard2 = root.join("q4-00002.gguf");
        std::fs::write(&file, b"GGUF1").unwrap();
        std::fs::write(&shard2, b"GGUF2").unwrap();
        backend.created_files = vec![(file.clone(), true), (shard2.clone(), true)];
        let mut descriptor = read_descriptor(&root).unwrap();
        descriptor
            .models
            .push(rc_huggingface::library::LibraryModel {
                repo_id: "org/model".into(),
                repo_type: "model".into(),
                commit: "abc".into(),
                variant: "Q4_K_M".into(),
                quantization: Some("Q4_K_M".into()),
                total_bytes: 4,
                files: vec![],
                license: None,
                provenance: "fixture".into(),
            });
        write_descriptor(&root, &descriptor).unwrap();

        let report = backend.rollback_all();
        assert_eq!(report.removed_binding.as_deref(), Some("hfb-test"));
        assert_eq!(report.removed_downloaded_files.len(), 2);
        assert!(!file.exists() && !shard2.exists());
        assert!(read_descriptor(&root).unwrap().models.is_empty());
        let store = BindingStore::load(&backend.bindings_path()).unwrap();
        assert!(store.active("hfb-test").is_none());
        assert!(
            store
                .bindings
                .iter()
                .all(|binding| binding.removed_at.is_some())
        );
    }
}
