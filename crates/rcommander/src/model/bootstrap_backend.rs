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
use rc_huggingface::hub::{FileEntry, HubClient};
use rc_huggingface::library::{
    LocalStorageConfig, ResolvedStorage, read_descriptor, safe_join, write_descriptor,
};
use rc_huggingface::register::{BINDING_STORE_VERSION, BindingStore, RuntimeBinding};
use rc_llm::StreamControl;
use rc_network::egress::EgressBroker;
use rc_runtime::bootstrap::{
    BootstrapRuntime, ExactLibrary, ModelCandidate, SetupProposal, StorageChoice,
};
use rc_runtime::bootstrap_qualification::QualificationReport;
use rc_runtime::bootstrap_run::{
    ApprovedManifest, BootstrapRunBackend, DownloadedModel, EffectiveConfig, LoadedModel,
    ManifestFile, PromptProbe, RegisteredModel, ResolvedModel, RollbackReport, RuntimeCheck,
    StorageTarget, manifest_matches_resolved,
};
use rc_runtime::llama_cpp::{
    GpuSelection, LlamaCppCapabilities, LlamaCppConfig, LlamaServer, probe_llama_cpp,
};
use rc_runtime::maintenance::{
    BoundedMaintenanceHelper, MAINTENANCE_VERSION, MaintenanceKind, MaintenanceRequest,
    approve_request,
};
use rc_runtime::runtime_distribution::{self, TrustedRuntimeCatalog};
use rc_runtime::runtime_store::{self, RuntimeVersionInfo};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Capture the approved directory independently of the automatic volume policy.
pub(super) fn inspect_bootstrap_folder(path: &Path) -> Result<StorageChoice, String> {
    let root = path
        .canonicalize()
        .map_err(|_| "bootstrap.err.storage_missing".to_string())?;
    if !root.is_dir() || root.to_str().is_none() {
        return Err("bootstrap.err.storage_missing".into());
    }
    let descriptor = root.join(rc_huggingface::library::DESCRIPTOR_NAME);
    let library_id = match descriptor.symlink_metadata() {
        Ok(meta) if meta.is_file() => Some(
            read_descriptor(&root)
                .map_err(|_| "bootstrap.err.storage_identity".to_string())?
                .library_id
                .0,
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        _ => return Err("bootstrap.err.storage_identity".into()),
    };
    Ok(StorageChoice {
        mount: root.to_string_lossy().into_owned(),
        available_bytes: rc_core::drive::free_space(&root).map(|space| space.available),
        exact: Some(ExactLibrary {
            volume: rc_core::drive::volume_identity(&root),
            library_id,
        }),
    })
}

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
    manifest: Option<ApprovedManifest>,
    download_created: Vec<String>,
    download_preexisting: Vec<String>,
    binding_id: Option<String>,
    created_files: Vec<(PathBuf, bool)>,
    server: Option<LlamaServer>,
    capabilities: Option<LlamaCppCapabilities>,
    model_path: Option<PathBuf>,
    runtime_store_root: PathBuf,
    runtime_package_source: Option<PathBuf>,
    helper_consumed_request: Option<String>,
    discover_system_runtime: bool,
    trusted_runtime_catalog: TrustedRuntimeCatalog,
    trusted_catalog_error: Option<String>,
    bundled_runtime_root: Option<PathBuf>,
    pending_runtime_source: Option<PathBuf>,
    gpu_vendors_hint: Option<Vec<Option<String>>>,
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

fn manifest_entry(entry: &FileEntry) -> ManifestFile {
    ManifestFile {
        path: entry.path.clone(),
        size: entry.size.max(entry.lfs_size.unwrap_or(0)),
        sha256: entry.lfs_sha256.clone().or_else(|| {
            entry
                .oid
                .clone()
                .filter(|oid| oid.starts_with("sha256:"))
                .map(|oid| oid[7..].to_string())
        }),
    }
}

fn entry_from_manifest(file: &ManifestFile) -> FileEntry {
    FileEntry {
        path: file.path.clone(),
        size: file.size,
        oid: None,
        lfs_sha256: file.sha256.clone(),
        lfs_size: Some(file.size),
    }
}

fn variant_from_manifest(manifest: &ApprovedManifest) -> GgufVariant {
    GgufVariant {
        name: manifest.variant.clone(),
        quantization: manifest.quantization.clone(),
        shards: manifest.files.iter().map(entry_from_manifest).collect(),
        projector: manifest.projector.as_ref().map(entry_from_manifest),
        total_bytes: manifest.total_bytes,
    }
}

fn push_unique_file(files: &mut Vec<(PathBuf, bool)>, path: PathBuf, is_new: bool) {
    match files.iter_mut().find(|(existing, _)| existing == &path) {
        Some((_, recorded)) => *recorded = *recorded && is_new,
        None => files.push((path, is_new)),
    }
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
        let runtime_store_root = config_dir.join("runtimes").join("llama.cpp");
        let runtime_package_source = std::env::var_os("RC_LLAMA_RUNTIME_PACKAGE")
            .map(PathBuf::from)
            .filter(|path| path.is_dir());
        let mut trusted_runtime_catalog = TrustedRuntimeCatalog::embedded();
        let mut trusted_catalog_error = None;
        if let Some(path) = std::env::var_os("RC_RUNTIME_TRUST_CATALOG") {
            match std::fs::read_to_string(&path)
                .map_err(|error| error.to_string())
                .and_then(|text| {
                    TrustedRuntimeCatalog::parse(&text).map_err(|error| error.to_string())
                }) {
                Ok(catalog) => trusted_runtime_catalog = catalog,
                Err(error) => {
                    trusted_catalog_error = Some(format!(
                        "bootstrap.err.runtime_untrusted:trusted catalog could not be read: {error}"
                    ));
                }
            }
        }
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
            manifest: None,
            download_created: Vec::new(),
            download_preexisting: Vec::new(),
            binding_id: None,
            created_files: Vec::new(),
            server: None,
            capabilities: None,
            model_path: None,
            runtime_store_root,
            runtime_package_source,
            helper_consumed_request: None,
            discover_system_runtime: true,
            trusted_runtime_catalog,
            trusted_catalog_error,
            bundled_runtime_root: runtime_distribution::default_bundled_runtime_root(),
            pending_runtime_source: None,
            gpu_vendors_hint: None,
        }
    }

    /// Override the trusted runtime catalog (release packaging and tests must
    /// supply entries from an independent catalog, never from a package).
    pub fn set_trusted_runtime_catalog(&mut self, catalog: TrustedRuntimeCatalog) {
        self.trusted_runtime_catalog = catalog;
        self.trusted_catalog_error = None;
    }

    pub fn set_bundled_runtime_root(&mut self, root: Option<PathBuf>) {
        self.bundled_runtime_root = root;
    }

    pub fn set_gpu_vendors_hint(&mut self, vendors: Vec<Option<String>>) {
        self.gpu_vendors_hint = Some(vendors);
    }

    pub fn trusted_runtime_catalog(&self) -> &TrustedRuntimeCatalog {
        &self.trusted_runtime_catalog
    }

    pub fn runtime_capabilities(&self) -> Option<&LlamaCppCapabilities> {
        self.capabilities.as_ref()
    }

    /// Best trusted package for this host and the currently detected GPU vendors.
    pub fn recommended_runtime_entry(
        &self,
    ) -> Option<rc_runtime::runtime_distribution::TrustedRuntimeEntry> {
        let vendors = self.gpu_vendors_hint.clone().unwrap_or_else(|| {
            rc_runtime::bootstrap::collect_inventory()
                .gpus
                .into_iter()
                .map(|gpu| gpu.vendor)
                .collect()
        });
        self.trusted_runtime_catalog
            .recommended_for_host(std::env::consts::OS, std::env::consts::ARCH, &vendors)
            .cloned()
    }

    /// Install/update from the offered source (configured package source or a
    /// bundled trusted package). Fails honestly when no verified source exists.
    pub fn install_offered_runtime(&mut self) -> Result<String, String> {
        match self.runtime_install_request() {
            RuntimeCheck::Missing {
                install_request: Some(request),
                ..
            } => self.install_runtime(&request),
            RuntimeCheck::Missing { detail, .. } => Err(detail),
            RuntimeCheck::Ready { .. } => Err("bootstrap.err.runtime_already_ready".into()),
        }
    }

    /// Remove an inactive runtime version from the user store.
    pub fn remove_runtime_version(&mut self, version_id: &str) -> Result<(), String> {
        runtime_store::remove_runtime_version(&self.runtime_store_root, version_id)
            .map_err(|error| format!("bootstrap.err.runtime_store:{error}"))
    }

    /// Install a manually selected local runtime package after checking it
    /// against the trusted catalog. It is refused without changing anything
    /// when the package or its digest is not in the catalog.
    pub fn install_local_runtime_package(&mut self, source: &Path) -> Result<String, String> {
        self.runtime_package_source = Some(source.to_path_buf());
        self.pending_runtime_source = None;
        match self.runtime_install_request() {
            RuntimeCheck::Missing {
                install_request: Some(request),
                ..
            } => self.install_runtime(&request),
            RuntimeCheck::Missing { detail, .. } => Err(detail),
            RuntimeCheck::Ready { .. } => Err("bootstrap.err.runtime_already_ready".into()),
        }
    }

    /// Allow disabling PATH/home runtime discovery (used when verifying a clean
    /// first launch and when only the managed user store should be used).
    pub fn set_system_runtime_discovery(&mut self, enabled: bool) {
        self.discover_system_runtime = enabled;
    }

    /// User-space runtime store used by the verified package installer.
    pub fn runtime_store_root(&self) -> &Path {
        &self.runtime_store_root
    }

    /// Configure a prepared, verified runtime package directory for installation
    /// (used by desktop packaging and deterministic tests).
    pub fn set_runtime_package_source(&mut self, source: PathBuf) {
        self.runtime_package_source = Some(source);
    }

    pub fn runtime_versions(&self) -> Result<Vec<RuntimeVersionInfo>, String> {
        runtime_store::installed_versions(&self.runtime_store_root)
            .map_err(|error| format!("bootstrap.err.runtime_store:{error}"))
    }

    /// Switch to the previous installed runtime version after verifying it.
    pub fn rollback_runtime_version(&mut self) -> Result<String, String> {
        let installed = runtime_store::rollback_runtime(&self.runtime_store_root)
            .map_err(|error| format!("bootstrap.err.runtime_store:{error}"))?;
        self.program = Some(installed.executable.clone());
        self.capabilities = None;
        match self.probe_runtime_program(installed.executable) {
            RuntimeCheck::Ready { program, .. } => Ok(program),
            RuntimeCheck::Missing { detail, .. } => Err(detail),
        }
    }

    pub fn from_model(model: &mut Model, control: StreamControl) -> Self {
        let discover_system = model.runtime_discovery_override.unwrap_or(true);
        let program = if discover_system {
            model
                .hf_llama_program_for_bootstrap()
                .or_else(find_llama_program)
        } else {
            None
        };
        let mut backend = Self::new(
            model.hf_owner(),
            model.config_dir(),
            model.egress_broker(),
            model.settings.proxy.clone(),
            model.hf_token(),
            program,
            control,
        );
        if let Some(catalog) = &model.runtime_catalog_override {
            backend.set_trusted_runtime_catalog(catalog.clone());
        }
        if let Some(source) = &model.runtime_package_source_override {
            backend.set_runtime_package_source(source.clone());
        }
        if let Some(root) = &model.runtime_bundled_root_override {
            backend.set_bundled_runtime_root(Some(root.clone()));
        }
        if let Some(discover) = model.runtime_discovery_override {
            backend.set_system_runtime_discovery(discover);
        }
        backend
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
        // reviewed and downloaded as one manifest; llama.cpp loads the whole split
        // model from its first shard. The detected shard order is preserved.
        let files: Vec<ManifestFile> = variant.shards.iter().map(manifest_entry).collect();
        if files.is_empty() {
            return Err("bootstrap.err.model_variant_missing".into());
        }
        let projector = variant.projector.as_ref().map(manifest_entry);
        let size: u64 = files
            .iter()
            .chain(projector.iter())
            .map(|entry| entry.size)
            .sum();
        if size == 0 {
            return Err("bootstrap.err.model_size_unknown".into());
        }
        let license = info.license.clone().unwrap_or_else(|| "unknown".into());
        let manifest = ApprovedManifest {
            repo_id: info.id.clone(),
            commit: info.sha.clone(),
            variant: variant.name.clone(),
            quantization: variant.quantization.clone(),
            license: Some(license.clone()),
            files,
            projector,
            total_bytes: size,
            library_id: None,
            receipt_id: None,
        };
        manifest
            .validate()
            .map_err(|_| "bootstrap.err.manifest_invalid".to_string())?;
        let primary = manifest
            .files
            .first()
            .cloned()
            .ok_or_else(|| "bootstrap.err.model_variant_missing".to_string())?;
        self.variant = Some(variant);
        self.manifest = Some(manifest);
        self.repo_id = info.id.clone();
        self.commit = info.sha.clone();
        self.library = None;
        Ok(ResolvedModel {
            repo_id: info.id,
            file: primary.path,
            commit: info.sha,
            size_bytes: size,
            license,
            gated: info.gated || info.private,
            sha256: primary.sha256,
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
        let config = LocalStorageConfig::load(&path).map_err(|e| e.to_string())?;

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
        self.attach_storage(config, root, mount_text, observed_fingerprint, needed)
    }

    fn attach_storage(
        &mut self,
        mut config: LocalStorageConfig,
        root: PathBuf,
        mount_text: &str,
        observed_fingerprint: Option<String>,
        needed: u64,
    ) -> Result<StorageTarget, String> {
        let path = self.storage_config_path();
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
        if let Some(manifest) = &mut self.manifest {
            manifest.library_id = Some(resolved.library_id.0.clone());
        }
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
        let manifest = self
            .manifest
            .clone()
            .ok_or_else(|| "bootstrap.err.manifest_invalid".to_string())?;
        if !manifest_matches_resolved(&manifest, resolved) || manifest.variant != variant.name {
            return Err("bootstrap.err.manifest_invalid".into());
        }
        let library = self
            .library
            .clone()
            .ok_or_else(|| "bootstrap.err.storage_missing".to_string())?;
        if manifest
            .library_id
            .as_deref()
            .is_some_and(|id| id != library.library_id.0)
        {
            return Err("bootstrap.err.manifest_invalid".into());
        }
        let files: Vec<ReceiptFile> = manifest
            .files
            .iter()
            .chain(manifest.projector.iter())
            .map(|entry| ReceiptFile {
                path: entry.path.clone(),
                size: entry.size,
                sha256: entry.sha256.clone(),
            })
            .collect();
        let required: u64 = files.iter().map(|file| file.size).sum();
        if required != manifest.total_bytes {
            return Err("bootstrap.err.manifest_invalid".into());
        }
        // Remember which destinations already existed before this run writes
        // anything: only files this run creates are eligible for rollback.
        let mut preexisting_destinations = Vec::new();
        for file in &files {
            let actual = safe_join(&library.root, &file.path)
                .map_err(|_| "bootstrap.err.path".to_string())?;
            preexisting_destinations.push((file.path.clone(), actual.exists()));
        }
        let receipt_id = format!("bootstrap-{}", rc_runtime::bootstrap_agent::now_millis());
        let receipt = ReviewReceipt {
            version: 1,
            receipt_id: receipt_id.clone(),
            owner: self.owner.clone(),
            operation: "bootstrap.first-ai-setup".into(),
            repo_id: manifest.repo_id.clone(),
            commit: manifest.commit.clone(),
            variant: manifest.variant.clone(),
            files,
            license: manifest
                .license
                .clone()
                .or_else(|| Some(resolved.license.clone())),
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
        // The published receipt must still describe exactly the approved
        // manifest and library; a mismatch is refused instead of registered.
        let stored = ReviewReceipt::load(&library.root, &receipt.receipt_id)
            .map_err(|error| format!("bootstrap.err.receipt:{error}"))?;
        let expected_files: Vec<ReceiptFile> = manifest
            .files
            .iter()
            .chain(manifest.projector.iter())
            .map(|entry| ReceiptFile {
                path: entry.path.clone(),
                size: entry.size,
                sha256: entry.sha256.clone(),
            })
            .collect();
        if stored.files != expected_files
            || stored.repo_id != manifest.repo_id
            || stored.commit != manifest.commit
            || stored.variant != manifest.variant
            || stored.library_id != library.library_id
        {
            return Err("bootstrap.err.manifest_invalid".into());
        }
        let relative_paths: Vec<String> = manifest
            .files
            .iter()
            .chain(manifest.projector.iter())
            .map(|entry| entry.path.clone())
            .collect();
        for (relative, existed_before) in &preexisting_destinations {
            let actual =
                safe_join(&library.root, relative).map_err(|_| "bootstrap.err.path".to_string())?;
            if !actual.is_file() {
                return Err("bootstrap.err.download_unverified".into());
            }
            if *existed_before {
                if !self.download_preexisting.contains(relative) {
                    self.download_preexisting.push(relative.clone());
                }
            } else if !self.download_created.contains(relative) {
                self.download_created.push(relative.clone());
            }
            let is_new = !existed_before;
            match self
                .created_files
                .iter_mut()
                .find(|(path, _)| path == &actual)
            {
                Some((_, recorded_new)) => *recorded_new = *recorded_new || is_new,
                None => self.created_files.push((actual, is_new)),
            }
        }
        debug_assert_eq!(relative_paths.len(), preexisting_destinations.len());
        if let Some(current) = &mut self.manifest {
            current.receipt_id = Some(receipt.receipt_id.clone());
            current.library_id = Some(library.library_id.0.clone());
        }
        Ok(DownloadedModel {
            library_root: library.root.to_string_lossy().to_string(),
            relative_file: manifest
                .files
                .first()
                .map(|file| file.path.clone())
                .unwrap_or_else(|| resolved.file.clone()),
            size_bytes: required,
        })
    }

    pub fn register_downloaded(
        &mut self,
        downloaded: &DownloadedModel,
        config: &EffectiveConfig,
        now_ms: u64,
    ) -> Result<RegisteredModel, String> {
        let manifest = self
            .manifest
            .clone()
            .ok_or_else(|| "bootstrap.err.manifest_invalid".to_string())?;
        let library = self
            .library
            .clone()
            .ok_or_else(|| "bootstrap.err.storage_missing".to_string())?;
        let root = PathBuf::from(&downloaded.library_root);
        if std::fs::canonicalize(&root).ok() != std::fs::canonicalize(&library.root).ok()
            || manifest.repo_id != self.repo_id
            || manifest.commit != self.commit
            || manifest
                .library_id
                .as_deref()
                .is_some_and(|id| id != library.library_id.0)
        {
            return Err("bootstrap.err.manifest_invalid".into());
        }
        let relative_files: Vec<String> = manifest
            .files
            .iter()
            .map(|file| file.path.clone())
            .collect();
        if relative_files.first().map(String::as_str) != Some(downloaded.relative_file.as_str()) {
            return Err("bootstrap.err.manifest_invalid".into());
        }
        // Every approved shard and projector must still exist with its reviewed
        // size before a binding points the runtime at it.
        for file in manifest.files.iter().chain(manifest.projector.iter()) {
            let path = safe_join(&library.root, &file.path)
                .map_err(|_| "bootstrap.err.path".to_string())?;
            let metadata =
                std::fs::metadata(&path).map_err(|_| "bootstrap.err.model_missing".to_string())?;
            if !metadata.is_file() || metadata.len() != file.size {
                return Err("bootstrap.err.model_missing".into());
            }
        }
        let first = safe_join(&root, &downloaded.relative_file)
            .map_err(|_| "bootstrap.err.path".to_string())?;
        inspect_gguf_file(&first).map_err(|error| format!("bootstrap.err.gguf:{error:?}"))?;
        let variant = manifest.variant.replace(['.', '/'], "-");
        let alias = format!(
            "bootstrap-{}",
            manifest
                .variant
                .chars()
                .map(|character| if character.is_ascii_alphanumeric() {
                    character
                } else {
                    '-'
                })
                .collect::<String>()
        );
        let binding_id = format!("hfb-bootstrap-{variant}");
        let binding = RuntimeBinding {
            version: BINDING_STORE_VERSION,
            id: binding_id.clone(),
            owner: self.owner.clone(),
            repo_id: manifest.repo_id.clone(),
            commit: manifest.commit.clone(),
            variant: manifest.variant.clone(),
            library_id: library.library_id.clone(),
            runtime: RuntimeKind::LlamaCpp,
            registered_model: alias.clone(),
            relative_files,
            projector: manifest.projector.as_ref().map(|entry| entry.path.clone()),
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
        if let Some(manifest) = self.manifest.clone() {
            let binding_ok = BindingStore::load(&self.bindings_path())
                .ok()
                .and_then(|store| store.active(&registered.binding_id).cloned())
                .is_some_and(|binding| self.binding_matches_manifest(&binding, &manifest));
            if !binding_ok {
                return Err("bootstrap.err.binding_mismatch".into());
            }
        }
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

    fn binding_matches_manifest(
        &self,
        binding: &RuntimeBinding,
        manifest: &ApprovedManifest,
    ) -> bool {
        binding.active()
            && binding.owner == self.owner
            && binding.repo_id == manifest.repo_id
            && binding.commit == manifest.commit
            && binding.variant == manifest.variant
            && binding.relative_files
                == manifest
                    .files
                    .iter()
                    .map(|file| file.path.clone())
                    .collect::<Vec<_>>()
            && binding.projector == manifest.projector.as_ref().map(|file| file.path.clone())
            && manifest
                .library_id
                .as_deref()
                .is_none_or(|id| binding.library_id.0 == id)
            && self
                .library
                .as_ref()
                .is_none_or(|library| binding.library_id == library.library_id)
    }

    fn restore_library_from_run(
        &self,
        run: &rc_runtime::bootstrap_run::BootstrapRun,
        manifest: Option<&ApprovedManifest>,
    ) -> Option<ResolvedStorage> {
        let config = LocalStorageConfig::load(&self.storage_config_path()).ok()?;
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(downloaded) = &run.downloaded {
            candidates.push(PathBuf::from(&downloaded.library_root));
        }
        if let Some(storage) = &run.storage {
            candidates.push(PathBuf::from(&storage.library_root));
        }
        let from_id = candidates.is_empty();
        if from_id
            && let Some(id) = manifest.and_then(|manifest| manifest.library_id.as_deref())
            && let Some(entry) = config
                .libraries
                .iter()
                .find(|library| library.library_id.0 == id)
        {
            candidates.push(entry.root.clone());
        }
        for candidate in candidates {
            let canonical = std::fs::canonicalize(&candidate).unwrap_or(candidate);
            let Some(entry) = config.libraries.iter().find(|library| {
                std::fs::canonicalize(&library.root).ok().as_ref() == Some(&canonical)
                    || (std::fs::canonicalize(&library.root).is_err() && library.root == canonical)
            }) else {
                continue;
            };
            if rc_huggingface::library::LibraryId::parse(&entry.library_id.0).is_err() {
                continue;
            }
            if manifest
                .and_then(|manifest| manifest.library_id.as_deref())
                .is_some_and(|id| id != entry.library_id.0)
            {
                continue;
            }
            let observed = rc_core::drive::volume_identity(&entry.root);
            if let Ok(resolved) =
                config.resolve_target(Some(&entry.name), observed.as_deref(), None, 0)
            {
                return Some(resolved);
            }
        }
        None
    }

    /// Rebuild backend context from a persisted run to resume after an
    /// application restart without repeating already completed steps.
    ///
    /// The persisted manifest is the single source of truth for shard order,
    /// projector, revision, library identity and the binding; an inconsistent
    /// journal restores nothing rather than pointing at the wrong files.
    pub fn hydrate_from_run(&mut self, run: &rc_runtime::bootstrap_run::BootstrapRun) {
        if let Some(program) = &run.runtime_program {
            self.program = Some(PathBuf::from(program));
        }
        let manifest = match (&run.manifest, &run.resolved) {
            (Some(manifest), Some(resolved)) => {
                if manifest.validate().is_err() || !manifest_matches_resolved(manifest, resolved) {
                    return;
                }
                Some(manifest.clone())
            }
            (Some(manifest), None) => {
                if manifest.validate().is_err() {
                    return;
                }
                Some(manifest.clone())
            }
            (None, resolved) => {
                if let Some(resolved) = resolved {
                    self.repo_id = resolved.repo_id.clone();
                    self.commit = resolved.commit.clone();
                }
                None
            }
        };
        if let Some(manifest) = &manifest {
            self.repo_id = manifest.repo_id.clone();
            self.commit = manifest.commit.clone();
            self.variant = Some(variant_from_manifest(manifest));
            self.manifest = Some(manifest.clone());
        }
        self.library = self.restore_library_from_run(run, manifest.as_ref());
        let relative = run
            .downloaded
            .as_ref()
            .map(|downloaded| downloaded.relative_file.clone())
            .or_else(|| {
                manifest
                    .as_ref()
                    .and_then(|manifest| manifest.files.first().map(|file| file.path.clone()))
            });
        if let (Some(library), Some(relative)) = (&self.library, relative)
            && let Ok(path) = safe_join(&library.root, &relative)
        {
            self.model_path = Some(path);
        }
        if let Some(registered) = &run.registered {
            let mut restored_binding = None;
            if let Ok(store) = BindingStore::load(&self.bindings_path())
                && let Some(binding) = store.active(&registered.binding_id)
            {
                let matches = match &manifest {
                    Some(manifest) => self.binding_matches_manifest(binding, manifest),
                    None => {
                        binding.owner == self.owner
                            && binding.repo_id == self.repo_id
                            && binding.commit == self.commit
                            && self
                                .library
                                .as_ref()
                                .is_none_or(|library| binding.library_id == library.library_id)
                    }
                };
                if matches {
                    restored_binding = Some(binding.clone());
                }
            }
            if let Some(binding) = restored_binding {
                self.binding_id = Some(binding.id.clone());
                if self.variant.is_none() {
                    // Legacy journal without a manifest: rebuild the shard and
                    // projector list from the approved binding.
                    let shard = |path: &str| FileEntry {
                        path: path.to_string(),
                        size: 0,
                        oid: None,
                        lfs_sha256: None,
                        lfs_size: None,
                    };
                    self.variant = Some(GgufVariant {
                        name: binding.variant.clone(),
                        quantization: None,
                        shards: binding
                            .relative_files
                            .iter()
                            .map(|path| shard(path))
                            .collect(),
                        projector: binding.projector.as_deref().map(shard),
                        total_bytes: self
                            .model_path
                            .as_ref()
                            .and_then(|path| std::fs::metadata(path).ok())
                            .map(|metadata| metadata.len())
                            .unwrap_or(0),
                    });
                }
                if self.model_path.is_none()
                    && let Some(library) = &self.library
                    && let Some(first) = binding.relative_files.first()
                {
                    self.model_path = safe_join(&library.root, first).ok();
                }
            }
        }
        if self.created_files.is_empty()
            && let Some(library) = &self.library
        {
            for relative in &run.created_files {
                if let Ok(path) = safe_join(&library.root, relative) {
                    push_unique_file(&mut self.created_files, path, true);
                }
            }
            for relative in &run.kept_files {
                if let Ok(path) = safe_join(&library.root, relative) {
                    push_unique_file(&mut self.created_files, path, false);
                }
            }
            if run.created_files.is_empty() && run.kept_files.is_empty() && run.downloaded.is_some()
            {
                // Legacy journal without a creation record: keep every file
                // rather than risk deleting pre-existing user data.
                let files: Vec<String> = manifest
                    .as_ref()
                    .map(|manifest| {
                        manifest
                            .files
                            .iter()
                            .chain(manifest.projector.iter())
                            .map(|file| file.path.clone())
                            .collect()
                    })
                    .unwrap_or_else(|| {
                        run.downloaded
                            .as_ref()
                            .map(|downloaded| vec![downloaded.relative_file.clone()])
                            .unwrap_or_default()
                    });
                for relative in files {
                    if let Ok(path) = safe_join(&library.root, &relative) {
                        push_unique_file(&mut self.created_files, path, false);
                    }
                }
            }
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
            let variant = self
                .manifest
                .as_ref()
                .map(|manifest| manifest.variant.clone())
                .or_else(|| self.variant.as_ref().map(|variant| variant.name.clone()));
            let before = descriptor.models.len();
            descriptor.models.retain(|model| {
                !(model.repo_id == self.repo_id
                    && model.commit == self.commit
                    && variant
                        .as_deref()
                        .is_none_or(|variant| model.variant == variant))
            });
            if descriptor.models.len() != before {
                let _ = write_descriptor(&library.root, &descriptor);
            }
        }
        report
    }
}

impl DesktopBootstrapBackend {
    pub fn qualify_loaded(&mut self, loaded: &LoadedModel) -> Option<QualificationReport> {
        if self.binding_id.as_deref() != Some(loaded.handle.as_str()) {
            return None;
        }
        let server = self.server.as_mut()?;
        let alias = server.alias.clone();
        let control = StreamControl::default();
        Some(
            rc_runtime::bootstrap_qualification::run_bootstrap_qualification(
                &alias,
                rc_runtime::bootstrap_agent::now_millis(),
                |case| {
                    let mut streamed = String::new();
                    let reply = server
                        .chat_stream(case.prompt, case.max_tokens, &control, &mut |chunk| {
                            streamed.push_str(chunk)
                        })
                        .map_err(|error| error.to_string())?;
                    if reply.text.trim().is_empty() {
                        Ok(streamed)
                    } else {
                        Ok(reply.text)
                    }
                },
            ),
        )
    }

    fn probe_runtime_program(&mut self, program: PathBuf) -> RuntimeCheck {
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

    fn bundled_runtime_source(&self) -> Option<PathBuf> {
        let root = self.bundled_runtime_root.clone()?;
        let sources = runtime_distribution::bundled_runtime_sources(&root);
        if sources.is_empty() {
            return None;
        }
        let vendors = self.gpu_vendors_hint.clone().unwrap_or_else(|| {
            rc_runtime::bootstrap::collect_inventory()
                .gpus
                .into_iter()
                .map(|gpu| gpu.vendor)
                .collect()
        });
        let recommended = self
            .trusted_runtime_catalog
            .recommended_for_host(std::env::consts::OS, std::env::consts::ARCH, &vendors)
            .map(|entry| entry.package.clone())?;
        sources.into_iter().find(|source| {
            self.trusted_runtime_catalog
                .verify_source(source)
                .is_ok_and(|package| package == recommended)
        })
    }

    fn trusted_install_manifest(
        &self,
        source: &Path,
    ) -> Result<rc_runtime::llama_cpp::RuntimePackage, String> {
        let package = self
            .trusted_runtime_catalog
            .verify_source(source)
            .map_err(|error| format!("bootstrap.err.runtime_untrusted:{error}"))?;
        if !package.target_os.eq_ignore_ascii_case(std::env::consts::OS)
            || !package
                .target_arch
                .eq_ignore_ascii_case(std::env::consts::ARCH)
        {
            return Err("bootstrap.err.runtime_platform".into());
        }
        Ok(package)
    }

    fn runtime_install_request(&mut self) -> RuntimeCheck {
        if let Some(error) = &self.trusted_catalog_error {
            return RuntimeCheck::Missing {
                install_request: None,
                detail: error.clone(),
            };
        }
        let source = if let Some(source) = self.runtime_package_source.clone() {
            source
        } else if let Some(source) = self.bundled_runtime_source() {
            source
        } else {
            return RuntimeCheck::Missing {
                install_request: None,
                detail: "bootstrap.err.runtime_missing".into(),
            };
        };
        let package = match self.trusted_install_manifest(&source) {
            Ok(package) => package,
            Err(detail) => {
                return RuntimeCheck::Missing {
                    install_request: None,
                    detail,
                };
            }
        };
        let digest = match runtime_store::runtime_package_digest(&package) {
            Ok(digest) => digest,
            Err(error) => {
                return RuntimeCheck::Missing {
                    install_request: None,
                    detail: format!("bootstrap.err.runtime_package:{error}"),
                };
            }
        };
        let request = MaintenanceRequest {
            version: MAINTENANCE_VERSION,
            request_id: format!(
                "runtime-install-{}-{}",
                package.runtime_version,
                &digest[..12]
            ),
            owner: self.owner.clone(),
            machine_id: host_machine_id(),
            kind: MaintenanceKind::RuntimePackageInstall,
            targets: vec![self.runtime_store_root.to_string_lossy().to_string()],
            artifact_sha256: Some(digest),
            package_version: Some(package.runtime_version.clone()),
            current_state: "runtime-missing".into(),
            expires_at: now_seconds() + 900,
        };
        self.pending_runtime_source = Some(source);
        RuntimeCheck::Missing {
            install_request: Some(request),
            detail: "bootstrap.err.runtime_missing".into(),
        }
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
        if let Some(program) = self.program.clone() {
            return self.probe_runtime_program(program);
        }
        match runtime_store::current_runtime(&self.runtime_store_root) {
            Ok(Some(installed)) => return self.probe_runtime_program(installed.executable),
            Err(error) => {
                return RuntimeCheck::Missing {
                    install_request: None,
                    detail: format!("bootstrap.err.runtime_store:{error}"),
                };
            }
            Ok(None) => {}
        }
        if self.discover_system_runtime
            && let Some(program) = find_llama_program()
        {
            return self.probe_runtime_program(program);
        }
        self.runtime_install_request()
    }

    fn install_runtime(
        &mut self,
        request: &rc_runtime::maintenance::MaintenanceRequest,
    ) -> Result<String, String> {
        let source = self
            .pending_runtime_source
            .clone()
            .or_else(|| self.runtime_package_source.clone())
            .ok_or_else(|| "bootstrap.err.helper_unavailable".to_string())?;
        let package = self.trusted_install_manifest(&source)?;
        let machine_id = host_machine_id();
        let now = now_seconds();
        let approval = approve_request(request, &self.owner, &machine_id, now)
            .map_err(|error| format!("bootstrap.err.helper:{error}"))?;
        let mut helper = BoundedMaintenanceHelper::new(
            self.owner.clone(),
            machine_id,
            self.runtime_store_root.clone(),
        )
        .with_consumed_request(self.helper_consumed_request.clone());
        let installed = helper
            .execute_runtime_install(request, &approval, &source, &package, now)
            .map_err(|error| format!("bootstrap.err.helper:{error}"))?;
        self.helper_consumed_request = helper.consumed_request_id().map(str::to_string);
        self.pending_runtime_source = None;
        let program = installed.executable;
        self.program = Some(program.clone());
        self.capabilities = None;
        match self.probe_runtime_program(program.clone()) {
            RuntimeCheck::Ready { program, .. } => Ok(program),
            RuntimeCheck::Missing { detail, .. } => Err(detail),
        }
    }

    fn resolve_model(&mut self, candidate: &ModelCandidate) -> Result<ResolvedModel, String> {
        self.resolve_candidate(candidate)
    }

    fn storage_target(&mut self, mount: &str, needed_bytes: u64) -> Result<StorageTarget, String> {
        self.ensure_storage(mount, needed_bytes)
    }

    fn exact_storage(
        &mut self,
        mount: &str,
        identity: &ExactLibrary,
        needed: u64,
    ) -> Result<StorageTarget, String> {
        let root = Path::new(mount);
        let current = inspect_bootstrap_folder(root)?;
        if current.mount != mount || current.exact.as_ref() != Some(identity) {
            return Err("bootstrap.err.storage_identity".into());
        }
        let Some(free) = current.available_bytes else {
            return Err("bootstrap.err.storage_missing".into());
        };
        if free < needed {
            return Err("bootstrap.err.storage_short".into());
        }
        let config = LocalStorageConfig::load(&self.storage_config_path())
            .map_err(|error| error.to_string())?;
        if let Some(library) = config.libraries.iter().find(|entry| entry.root == root) {
            let (resolved, available) = Self::resolve_selected_library(
                &config,
                &library.name,
                identity.volume.as_deref(),
                needed,
            )?;
            return self.finish_storage_selection(resolved, available, mount);
        }
        self.attach_storage(
            config,
            root.to_owned(),
            mount,
            identity.volume.clone(),
            needed,
        )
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

    fn qualify(
        &mut self,
        loaded: &LoadedModel,
    ) -> Option<rc_runtime::bootstrap_qualification::QualificationReport> {
        self.qualify_loaded(loaded)
    }

    fn unload(&mut self, _loaded: &LoadedModel) {
        self.server.take();
    }

    fn rollback(&mut self, _run: &rc_runtime::bootstrap_run::BootstrapRun) -> RollbackReport {
        self.rollback_all()
    }

    fn approved_manifest(&self) -> Option<ApprovedManifest> {
        self.manifest.clone()
    }

    fn download_record(&self) -> (Vec<String>, Vec<String>) {
        (
            self.download_created.clone(),
            self.download_preexisting.clone(),
        )
    }

    fn is_loaded(&self, loaded: &LoadedModel) -> bool {
        self.server.is_some() && self.binding_id.as_deref() == Some(loaded.handle.as_str())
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
    fn exact_folder_wins_over_nested_default_and_rejects_replaced_identity() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        let root = dir.path().join("chosen");
        let nested = root.join("old");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&nested).unwrap();
        let mut config = LocalStorageConfig::default();
        config.attach("old", &nested, None, true).unwrap();
        config.save(&cfg.join("hf_storage.json")).unwrap();
        let mut backend = backend_at(&cfg);
        let choice = inspect_bootstrap_folder(&root).unwrap();
        let exact = choice.exact.as_ref().unwrap();
        assert!(
            backend
                .exact_storage(&choice.mount, exact, u64::MAX)
                .is_err()
        );
        assert!(!root.join("rc-model-library.json").exists());
        let target = backend.exact_storage(&choice.mount, exact, 1).unwrap();
        assert_eq!(
            PathBuf::from(target.library_root),
            std::fs::canonicalize(&root).unwrap()
        );
        assert!(!root.join("rc-models").exists());
        let choice = inspect_bootstrap_folder(&root).unwrap();
        let mut changed = choice.exact.unwrap();
        changed.library_id = Some("different".into());
        assert!(backend.exact_storage(&choice.mount, &changed, 1).is_err());
        let config = LocalStorageConfig::load(&cfg.join("hf_storage.json")).unwrap();
        assert_eq!(config.default_library.as_deref(), Some("old"));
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

    fn fixture_proposal() -> SetupProposal {
        SetupProposal {
            version: rc_runtime::bootstrap::BOOTSTRAP_PROPOSAL_VERSION,
            candidate: candidate(),
            runtime: BootstrapRuntime::LlamaCpp,
            runtime_present: true,
            backend: "cpu".into(),
            threads: 4,
            context_tokens: 2048,
            estimated_need_bytes: Some(31),
            download_bytes: 31,
            copy_required: false,
            extra_copy_bytes: 0,
            storage: Some(rc_runtime::bootstrap::StorageChoice {
                exact: None,
                mount: "/unused".into(),
                available_bytes: Some(1000),
            }),
            changes: vec![],
            reasons: vec![],
            warnings: vec![],
            requires_approval: true,
        }
    }

    fn multipart_run(
        cfg: &Path,
        library: &Path,
        library_id: &rc_huggingface::library::LibraryId,
        manifest: &ApprovedManifest,
    ) -> rc_runtime::bootstrap_run::BootstrapRun {
        let s1 = manifest.files[0].path.clone();
        let s2 = manifest.files[1].path.clone();
        let projector = manifest.projector.as_ref().map(|file| file.path.clone());
        let binding_id = "hfb-bootstrap-Q4_K_M".to_string();
        let mut run = rc_runtime::bootstrap_run::BootstrapRun::new(
            "run-1",
            "alice",
            "machine-1",
            fixture_proposal(),
            Default::default(),
            1,
        );
        run.resolved = Some(ResolvedModel {
            repo_id: manifest.repo_id.clone(),
            file: s1.clone(),
            commit: manifest.commit.clone(),
            size_bytes: manifest.total_bytes,
            license: "apache-2.0".into(),
            gated: false,
            sha256: None,
        });
        run.manifest = Some(manifest.clone());
        run.storage = Some(StorageTarget {
            mount: "/unused".into(),
            library_root: library.to_string_lossy().to_string(),
            available_bytes: 1000,
        });
        run.downloaded = Some(DownloadedModel {
            library_root: library.to_string_lossy().to_string(),
            relative_file: s1.clone(),
            size_bytes: manifest.total_bytes,
        });
        run.registered = Some(RegisteredModel {
            binding_id: binding_id.clone(),
            alias: "bootstrap-Q4-K-M".into(),
        });
        run.created_files = vec![s1];
        run.kept_files = vec![s2];
        if let Some(projector) = &projector {
            run.kept_files.push(projector.clone());
        }
        run.step = rc_runtime::bootstrap_run::RunStep::Load;
        let binding = RuntimeBinding {
            version: BINDING_STORE_VERSION,
            id: binding_id,
            owner: "alice".into(),
            repo_id: manifest.repo_id.clone(),
            commit: manifest.commit.clone(),
            variant: manifest.variant.clone(),
            library_id: library_id.clone(),
            runtime: RuntimeKind::LlamaCpp,
            registered_model: "bootstrap-Q4-K-M".into(),
            relative_files: manifest.files.iter().map(|f| f.path.clone()).collect(),
            projector,
            copy_required: false,
            created_at: 1,
            last_test: None,
            last_benchmark: None,
            removed_at: None,
        };
        let mut store = BindingStore::default();
        store.upsert(binding).unwrap();
        store.save(&cfg.join("model-bindings.json")).unwrap();
        let mut descriptor = read_descriptor(library).unwrap();
        descriptor
            .models
            .push(rc_huggingface::library::LibraryModel {
                repo_id: manifest.repo_id.clone(),
                repo_type: "model".into(),
                commit: manifest.commit.clone(),
                variant: manifest.variant.clone(),
                quantization: manifest.quantization.clone(),
                total_bytes: manifest.total_bytes,
                files: vec![],
                license: Some("apache-2.0".into()),
                provenance: "fixture".into(),
            });
        write_descriptor(library, &descriptor).unwrap();
        run
    }

    #[test]
    fn hydrate_restores_exact_shards_projector_binding_and_safe_restart_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        let lib_root = dir.path().join("lib");
        std::fs::create_dir_all(&lib_root).unwrap();
        let mut config = LocalStorageConfig::default();
        let lib_id = config.attach("lib", &lib_root, None, true).unwrap();
        config.save(&cfg.join("hf_storage.json")).unwrap();
        let library = std::fs::canonicalize(&lib_root).unwrap();
        let s1 = "model-Q4-00001.gguf";
        let s2 = "model-Q4-00002.gguf";
        let proj = "mmproj-f16.gguf";
        std::fs::write(library.join(s1), b"GGUF-shard1").unwrap();
        std::fs::write(library.join(s2), b"USER-SHARD2").unwrap();
        std::fs::write(library.join(proj), b"USER-PROJ").unwrap();
        let manifest = ApprovedManifest {
            repo_id: "org/multi".into(),
            commit: "abc123".into(),
            variant: "Q4_K_M".into(),
            quantization: Some("Q4_K_M".into()),
            license: Some("apache-2.0".into()),
            files: vec![
                ManifestFile {
                    path: s1.into(),
                    size: 11,
                    sha256: None,
                },
                ManifestFile {
                    path: s2.into(),
                    size: 11,
                    sha256: None,
                },
            ],
            projector: Some(ManifestFile {
                path: proj.into(),
                size: 9,
                sha256: None,
            }),
            total_bytes: 31,
            library_id: Some(lib_id.0.clone()),
            receipt_id: Some("bootstrap-1".into()),
        };
        manifest.validate().unwrap();
        let run = multipart_run(&cfg, &library, &lib_id, &manifest);
        let mut backend = backend_at(&cfg);
        backend.hydrate_from_run(&run);
        assert_eq!(backend.manifest.as_ref(), Some(&manifest));
        let variant = backend.variant.as_ref().unwrap();
        assert_eq!(variant.name, "Q4_K_M");
        let paths: Vec<&str> = variant.shards.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec![s1, s2]);
        assert_eq!(
            variant.projector.as_ref().map(|f| f.path.as_str()),
            Some(proj)
        );
        assert_eq!(variant.total_bytes, 31);
        assert_eq!(
            backend.library.as_ref().map(|l| l.library_id.clone()),
            Some(lib_id.clone())
        );
        assert_eq!(backend.model_path.as_ref().unwrap(), &library.join(s1));
        assert_eq!(backend.binding_id.as_deref(), Some("hfb-bootstrap-Q4_K_M"));
        assert!(backend.created_files.contains(&(library.join(s1), true)));
        assert!(backend.created_files.contains(&(library.join(s2), false)));
        assert!(backend.created_files.contains(&(library.join(proj), false)));

        let report = backend.rollback_all();
        assert_eq!(
            report.removed_binding.as_deref(),
            Some("hfb-bootstrap-Q4_K_M")
        );
        assert_eq!(report.removed_downloaded_files.len(), 1);
        assert!(!library.join(s1).exists());
        assert_eq!(std::fs::read(library.join(s2)).unwrap(), b"USER-SHARD2");
        assert_eq!(std::fs::read(library.join(proj)).unwrap(), b"USER-PROJ");
        assert_eq!(report.kept_files.len(), 2);
        assert!(read_descriptor(&library).unwrap().models.is_empty());
        let store = BindingStore::load(&cfg.join("model-bindings.json")).unwrap();
        assert!(store.active("hfb-bootstrap-Q4_K_M").is_none());
    }

    #[test]
    fn hydrate_refuses_mismatched_manifest_or_binding_and_keeps_user_files() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        let lib_root = dir.path().join("lib");
        std::fs::create_dir_all(&lib_root).unwrap();
        let mut config = LocalStorageConfig::default();
        let lib_id = config.attach("lib", &lib_root, None, true).unwrap();
        config.save(&cfg.join("hf_storage.json")).unwrap();
        let library = std::fs::canonicalize(&lib_root).unwrap();
        std::fs::write(library.join("a-00001.gguf"), b"GGUF-shard1").unwrap();
        std::fs::write(library.join("a-00002.gguf"), b"USER-SHARD2").unwrap();
        let manifest = ApprovedManifest {
            repo_id: "org/multi".into(),
            commit: "abc123".into(),
            variant: "Q4_K_M".into(),
            quantization: Some("Q4_K_M".into()),
            license: Some("apache-2.0".into()),
            files: vec![
                ManifestFile {
                    path: "a-00001.gguf".into(),
                    size: 11,
                    sha256: None,
                },
                ManifestFile {
                    path: "a-00002.gguf".into(),
                    size: 11,
                    sha256: None,
                },
            ],
            projector: None,
            total_bytes: 22,
            library_id: Some(lib_id.0.clone()),
            receipt_id: None,
        };
        let run = multipart_run(&cfg, &library, &lib_id, &manifest);

        // A journal whose manifest no longer matches the resolved revision
        // restores nothing that could be launched or deleted.
        let mut tampered = run.clone();
        tampered.manifest.as_mut().unwrap().repo_id = "org/other".into();
        let mut backend = backend_at(&cfg);
        backend.hydrate_from_run(&tampered);
        assert!(backend.variant.is_none());
        assert!(backend.manifest.is_none());
        assert!(backend.library.is_none());
        assert!(backend.created_files.is_empty());
        let report = backend.rollback_all();
        assert!(report.removed_downloaded_files.is_empty());
        assert!(library.join("a-00001.gguf").exists());
        let store = BindingStore::load(&cfg.join("model-bindings.json")).unwrap();
        assert!(store.active("hfb-bootstrap-Q4_K_M").is_some());

        // A binding removed or changed after registration is not used for load.
        let mut store = BindingStore::load(&cfg.join("model-bindings.json")).unwrap();
        store.unregister("hfb-bootstrap-Q4_K_M", 9).unwrap();
        store.save(&cfg.join("model-bindings.json")).unwrap();
        let mut backend = backend_at(&cfg);
        backend.hydrate_from_run(&run);
        assert!(backend.binding_id.is_none());
        let registered = run.registered.clone().unwrap();
        assert_eq!(
            backend
                .load_registered(
                    &registered,
                    &EffectiveConfig {
                        backend: "cpu".into(),
                        threads: 4,
                        context_tokens: 2048,
                        storage_mount: None,
                    },
                    ""
                )
                .unwrap_err(),
            "bootstrap.err.binding_mismatch"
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
            staging_root: root.join(rc_huggingface::library::STAGING_DIR),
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

    #[cfg(unix)]
    fn runtime_package_fixture(
        source: &Path,
        version: &str,
        device_line: &str,
    ) -> rc_runtime::llama_cpp::RuntimePackage {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(source).unwrap();
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"version: {version} (fixture)\"; exit 0; fi\nif [ \"$1\" = \"--list-devices\" ]; then echo \"Available devices:\"; echo \"{device_line}\"; exit 0; fi\nexit 1\n"
        );
        let executable = source.join("llama-server");
        std::fs::write(&executable, script).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(source.join("LICENSE"), b"MIT License").unwrap();
        std::fs::write(source.join("THIRD_PARTY_NOTICES.md"), b"llama.cpp MIT").unwrap();
        let package = rc_runtime::llama_cpp::build_runtime_package(
            source,
            rc_runtime::llama_cpp::RuntimePackageSpec {
                runtime_version: version.into(),
                target_os: std::env::consts::OS.into(),
                target_arch: std::env::consts::ARCH.into(),
                backend: "cpu".into(),
                executable: "llama-server".into(),
                files: vec!["llama-server".into()],
                license_spdx: "MIT".into(),
                upstream_url: "https://github.com/ggml-org/llama.cpp".into(),
                notices: vec!["LICENSE".into(), "THIRD_PARTY_NOTICES.md".into()],
            },
        )
        .unwrap();
        std::fs::write(
            source.join(rc_runtime::runtime_store::RUNTIME_MANIFEST_FILE),
            serde_json::to_vec_pretty(&package).unwrap(),
        )
        .unwrap();
        package
    }

    #[cfg(unix)]
    fn catalog_with(
        packages: &[rc_runtime::llama_cpp::RuntimePackage],
    ) -> rc_runtime::runtime_distribution::TrustedRuntimeCatalog {
        rc_runtime::runtime_distribution::TrustedRuntimeCatalog {
            version: rc_runtime::runtime_distribution::TRUSTED_CATALOG_VERSION,
            entries: packages
                .iter()
                .map(
                    |package| rc_runtime::runtime_distribution::TrustedRuntimeEntry {
                        package: package.clone(),
                        package_sha256: rc_runtime::runtime_store::runtime_package_digest(package)
                            .unwrap(),
                        source_url: "https://example.invalid/llama.cpp".into(),
                        source_revision: "fixture".into(),
                    },
                )
                .collect(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn runtime_package_installs_updates_rolls_back_in_user_store_and_detects_gpu() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("profile");
        std::fs::create_dir_all(&cfg).unwrap();
        let source_v1 = dir.path().join("pkg-v1");
        let source_v2 = dir.path().join("pkg-v2");
        let package_v1 =
            runtime_package_fixture(&source_v1, "3600", "  Vulkan0: Fixture GPU (2048 MiB)");
        let package_v2 =
            runtime_package_fixture(&source_v2, "3700", "  CUDA0: Fixture GPU (4096 MiB)");
        let mut backend = backend_at(&cfg);
        backend.set_system_runtime_discovery(false);
        backend.set_trusted_runtime_catalog(catalog_with(&[package_v1.clone(), package_v2]));
        backend.set_runtime_package_source(source_v1.clone());

        let check = backend.check_runtime(BootstrapRuntime::LlamaCpp);
        let RuntimeCheck::Missing {
            install_request: Some(request),
            detail,
        } = check
        else {
            panic!("expected runtime install request, got {check:?}");
        };
        assert_eq!(detail, "bootstrap.err.runtime_missing");
        assert!(request.targets[0].ends_with("runtimes/llama.cpp"));
        let installed_program = backend.install_runtime(&request).unwrap();
        assert!(
            Path::new(&installed_program).starts_with(backend.runtime_store_root()),
            "runtime must live in the profile user store"
        );
        assert!(Path::new(&installed_program).is_file());
        assert!(source_v1.join("llama-server").is_file());
        let versions = backend.runtime_versions().unwrap();
        assert_eq!(versions.len(), 1);
        assert!(versions[0].active);
        assert_eq!(versions[0].runtime_version, "3600");
        match backend.check_runtime(BootstrapRuntime::LlamaCpp) {
            RuntimeCheck::Ready {
                gpu_backend,
                version,
                ..
            } => {
                assert_eq!(gpu_backend.as_deref(), Some("Vulkan"));
                assert_eq!(version.as_deref(), Some("3600 (fixture)"));
            }
            other => panic!("installed runtime should be ready, got {other:?}"),
        }
        // The single-use request cannot be replayed through a fresh helper.
        assert!(backend.install_runtime(&request).is_err());

        // Updating installs a second version and activates it.
        backend.set_runtime_package_source(source_v2.clone());
        let check = backend.check_runtime(BootstrapRuntime::LlamaCpp);
        // The current runtime is ready; a rollback target is still listed.
        assert!(matches!(check, RuntimeCheck::Ready { .. }));
        let update_request = backend.runtime_install_request();
        let RuntimeCheck::Missing {
            install_request: Some(update_request),
            ..
        } = update_request
        else {
            panic!("expected update request");
        };
        backend.install_runtime(&update_request).unwrap();
        let versions = backend.runtime_versions().unwrap();
        assert_eq!(versions.len(), 2);
        assert!(
            versions
                .iter()
                .any(|v| v.active && v.runtime_version == "3700")
        );
        assert!(
            versions
                .iter()
                .any(|v| v.previous && v.runtime_version == "3600")
        );
        match backend.check_runtime(BootstrapRuntime::LlamaCpp) {
            RuntimeCheck::Ready { gpu_backend, .. } => {
                assert_eq!(gpu_backend.as_deref(), Some("CUDA"))
            }
            other => panic!("updated runtime should be ready, got {other:?}"),
        }

        // Rollback verifies and re-probes the previous version.
        let rolled = backend.rollback_runtime_version().unwrap();
        assert_eq!(
            backend
                .runtime_versions()
                .unwrap()
                .iter()
                .filter(|v| v.active)
                .count(),
            1
        );
        assert!(
            backend
                .runtime_versions()
                .unwrap()
                .iter()
                .any(|v| v.active && v.runtime_version == "3600")
        );
        match backend.check_runtime(BootstrapRuntime::LlamaCpp) {
            RuntimeCheck::Ready {
                program,
                gpu_backend,
                ..
            } => {
                assert_eq!(program, rolled);
                assert_eq!(gpu_backend.as_deref(), Some("Vulkan"));
            }
            other => panic!("rolled back runtime should be ready, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn untrusted_packages_are_refused_and_bundled_trusted_packages_can_be_removed() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("profile");
        std::fs::create_dir_all(&cfg).unwrap();
        let source_v1 = dir.path().join("pkg-v1");
        let source_v2 = dir.path().join("pkg-v2");
        let source_untrusted = dir.path().join("pkg-untrusted");
        let package_v1 =
            runtime_package_fixture(&source_v1, "3600", "  CUDA0: Fixture GPU (2048 MiB)");
        let package_v2 =
            runtime_package_fixture(&source_v2, "3700", "  CUDA0: Fixture GPU (2048 MiB)");
        let _untrusted =
            runtime_package_fixture(&source_untrusted, "3900", "  CUDA0: Fixture GPU (1 MiB)");
        let bundled_root = dir.path().join("bundled");
        let bundled_v1 = bundled_root.join("3600-cpu");
        std::fs::create_dir_all(&bundled_v1).unwrap();
        for name in ["llama-server", "LICENSE", "THIRD_PARTY_NOTICES.md"] {
            std::fs::copy(source_v1.join(name), bundled_v1.join(name)).unwrap();
        }
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            bundled_v1.join("llama-server"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::fs::write(
            bundled_v1.join(rc_runtime::runtime_store::RUNTIME_MANIFEST_FILE),
            serde_json::to_vec_pretty(&package_v1).unwrap(),
        )
        .unwrap();

        let mut backend = backend_at(&cfg);
        backend.set_system_runtime_discovery(false);
        backend.set_trusted_runtime_catalog(catalog_with(&[package_v1.clone(), package_v2]));
        backend.set_bundled_runtime_root(Some(bundled_root));
        backend.set_gpu_vendors_hint(vec![Some("NVIDIA".into())]);

        // Bundled trusted package is offered automatically for the host.
        let check = backend.check_runtime(BootstrapRuntime::LlamaCpp);
        let RuntimeCheck::Missing {
            install_request: Some(request),
            ..
        } = check
        else {
            panic!("expected bundled runtime request, got {check:?}");
        };
        let installed = backend.install_runtime(&request).unwrap();
        assert!(Path::new(&installed).starts_with(backend.runtime_store_root()));
        let versions = backend.runtime_versions().unwrap();
        assert_eq!(versions.len(), 1);
        assert!(versions[0].active);
        assert_eq!(versions[0].runtime_version, "3600");
        // Active version cannot be removed.
        assert!(
            backend
                .remove_runtime_version(&versions[0].version_id)
                .is_err()
        );
        assert_eq!(backend.runtime_versions().unwrap().len(), 1);

        // Manual local package: untrusted is refused without touching the store.
        let before = backend.runtime_versions().unwrap().len();
        let refused = backend
            .install_local_runtime_package(&source_untrusted)
            .unwrap_err();
        assert!(
            refused.starts_with("bootstrap.err.runtime_untrusted"),
            "{refused}"
        );
        assert_eq!(backend.runtime_versions().unwrap().len(), before);

        // Trusted manual package is installed as an update and can be removed
        // after rolling back.
        backend.install_local_runtime_package(&source_v2).unwrap();
        let versions = backend.runtime_versions().unwrap();
        assert_eq!(versions.len(), 2);
        let active = versions.iter().find(|v| v.active).unwrap().clone();
        let previous = versions.iter().find(|v| v.previous).unwrap().clone();
        assert_eq!(active.runtime_version, "3700");
        assert_eq!(previous.runtime_version, "3600");
        assert!(backend.remove_runtime_version(&active.version_id).is_err());
        backend.rollback_runtime_version().unwrap();
        backend.remove_runtime_version(&active.version_id).unwrap();
        let versions = backend.runtime_versions().unwrap();
        assert_eq!(versions.len(), 1);
        assert!(versions[0].active);
        assert_eq!(versions[0].runtime_version, "3600");

        // A trusted catalog package built for another platform is refused with a
        // platform error before any install is attempted.
        let other_cfg = dir.path().join("profile-other");
        std::fs::create_dir_all(&other_cfg).unwrap();
        let mut foreign = package_v1.clone();
        foreign.target_os = "plan9".into();
        std::fs::write(
            source_v1.join(rc_runtime::runtime_store::RUNTIME_MANIFEST_FILE),
            serde_json::to_vec_pretty(&foreign).unwrap(),
        )
        .unwrap();
        let mut foreign_backend = backend_at(&other_cfg);
        foreign_backend.set_system_runtime_discovery(false);
        foreign_backend.set_trusted_runtime_catalog(catalog_with(&[foreign]));
        foreign_backend.set_runtime_package_source(source_v1.clone());
        match foreign_backend.check_runtime(BootstrapRuntime::LlamaCpp) {
            RuntimeCheck::Missing {
                install_request: None,
                detail,
            } => assert_eq!(detail, "bootstrap.err.runtime_platform"),
            other => panic!("expected platform refusal, got {other:?}"),
        }
        assert!(!other_cfg.join("runtimes").exists());
        // Restore the original manifest for the remaining manual-update steps.
        std::fs::write(
            source_v1.join(rc_runtime::runtime_store::RUNTIME_MANIFEST_FILE),
            serde_json::to_vec_pretty(&package_v1).unwrap(),
        )
        .unwrap();
    }
}
