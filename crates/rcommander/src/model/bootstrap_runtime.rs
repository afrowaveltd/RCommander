//! Desktop runtime manager: installed llama.cpp versions, trusted package
//! offers, local package selection by folder dialog, rollback and removal.

use crate::model::Model;
use crate::model::bootstrap_backend::DesktopBootstrapBackend;
use crate::model::dir_picker::{DirPickerOutcome, DirPickerTarget};
use rc_llm::StreamControl;
use rc_runtime::bootstrap::BootstrapRuntime;
use rc_runtime::bootstrap_run::{BootstrapRunBackend, RuntimeCheck};
use rc_runtime::llama_cpp::LlamaCppCapabilities;
use rc_runtime::runtime_store::RuntimeVersionInfo;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeStatusView {
    pub ready: bool,
    pub program: Option<String>,
    pub version: Option<String>,
    pub gpu_backend: Option<String>,
    pub devices: Vec<String>,
    pub cpu_fallback: bool,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeCatalogView {
    pub runtime_version: String,
    pub backend: String,
    pub target_os: String,
    pub target_arch: String,
    pub license: String,
    pub source_url: String,
    pub source_revision: String,
    pub package_sha256: String,
}

#[derive(Clone, Debug, Default)]
pub struct RuntimeManagerUi {
    pub loaded: bool,
    pub status: Option<RuntimeStatusView>,
    pub recommended: Option<RuntimeCatalogView>,
    pub versions: Vec<RuntimeVersionInfo>,
    pub package_input: Option<String>,
    pub pending_remove: Option<String>,
    pub message: Option<String>,
    pub error: Option<String>,
}

fn device_lines(capabilities: &LlamaCppCapabilities) -> Vec<String> {
    capabilities
        .devices
        .iter()
        .map(|device| format!("{}: {}", device.backend.label(), device.name))
        .collect()
}

impl Model {
    pub fn bootstrap_runtime_refresh(&mut self) {
        let (status, recommended, versions, versions_error) = {
            let mut backend = DesktopBootstrapBackend::from_model(self, StreamControl::default());
            let check = backend.check_runtime(BootstrapRuntime::LlamaCpp);
            let capabilities = backend.runtime_capabilities().cloned();
            let status = match check {
                RuntimeCheck::Ready {
                    program,
                    version,
                    gpu_backend,
                } => RuntimeStatusView {
                    ready: true,
                    program: Some(program),
                    version,
                    gpu_backend,
                    devices: capabilities.as_ref().map(device_lines).unwrap_or_default(),
                    cpu_fallback: capabilities.as_ref().is_some_and(|caps| caps.cpu_fallback),
                    detail: None,
                },
                RuntimeCheck::Missing { detail, .. } => RuntimeStatusView {
                    ready: false,
                    program: None,
                    version: None,
                    gpu_backend: None,
                    devices: capabilities.as_ref().map(device_lines).unwrap_or_default(),
                    cpu_fallback: capabilities.as_ref().is_some_and(|caps| caps.cpu_fallback),
                    detail: Some(detail),
                },
            };
            let recommended = backend
                .recommended_runtime_entry()
                .map(|entry| RuntimeCatalogView {
                    runtime_version: entry.package.runtime_version,
                    backend: entry.package.backend,
                    target_os: entry.package.target_os,
                    target_arch: entry.package.target_arch,
                    license: entry.package.license_spdx,
                    source_url: entry.source_url,
                    source_revision: entry.source_revision,
                    package_sha256: entry.package_sha256,
                });
            let (versions, versions_error) = match backend.runtime_versions() {
                Ok(versions) => (versions, None),
                Err(error) => (Vec::new(), Some(error)),
            };
            (status, recommended, versions, versions_error)
        };
        self.runtime_manager.loaded = true;
        self.runtime_manager.status = Some(status);
        self.runtime_manager.recommended = recommended;
        self.runtime_manager.versions = versions;
        if let Some(error) = versions_error
            && self.runtime_manager.error.is_none()
        {
            self.runtime_manager.error = Some(error);
        }
    }

    fn bootstrap_runtime_finish(&mut self, result: Result<String, String>, success_key: &str) {
        match result {
            Ok(_) => {
                self.runtime_manager.message = Some(success_key.into());
                self.runtime_manager.error = None;
                self.runtime_manager.package_input = None;
                self.runtime_manager.pending_remove = None;
            }
            Err(detail) => {
                self.runtime_manager.error = Some(detail);
                self.runtime_manager.message = None;
            }
        }
        self.bootstrap_runtime_refresh();
    }

    pub fn bootstrap_runtime_install_offered(&mut self) {
        let result = {
            let mut backend = DesktopBootstrapBackend::from_model(self, StreamControl::default());
            backend.install_offered_runtime()
        };
        self.bootstrap_runtime_finish(result, "bootstrap.runtime.installed");
    }

    pub fn bootstrap_runtime_install_selected(&mut self) {
        let Some(path) = self.runtime_manager.package_input.clone() else {
            self.runtime_manager.error = Some("bootstrap.runtime.error.no_package".into());
            return;
        };
        let result = {
            let mut backend = DesktopBootstrapBackend::from_model(self, StreamControl::default());
            backend.install_local_runtime_package(&PathBuf::from(path))
        };
        self.bootstrap_runtime_finish(result, "bootstrap.runtime.installed");
    }

    pub fn bootstrap_runtime_rollback(&mut self) {
        let result = {
            let mut backend = DesktopBootstrapBackend::from_model(self, StreamControl::default());
            backend.rollback_runtime_version()
        };
        self.bootstrap_runtime_finish(result, "bootstrap.runtime.rolled_back");
    }

    pub fn bootstrap_runtime_remove(&mut self, version_id: &str) {
        let result = {
            let mut backend = DesktopBootstrapBackend::from_model(self, StreamControl::default());
            backend
                .remove_runtime_version(version_id)
                .map(|()| String::new())
        };
        self.bootstrap_runtime_finish(result, "bootstrap.runtime.removed");
    }

    pub fn bootstrap_runtime_browse(&mut self) {
        let start = self
            .runtime_manager
            .package_input
            .as_deref()
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
            .or_else(|| rc_core::drive::home_dir().filter(|path| path.is_dir()))
            .unwrap_or_else(|| self.config_dir());
        self.dir_picker_open(&start, DirPickerTarget::RuntimePackage);
    }

    pub fn bootstrap_runtime_apply_picker_outcome(&mut self, outcome: DirPickerOutcome) -> bool {
        match outcome {
            DirPickerOutcome::Chosen {
                target: DirPickerTarget::RuntimePackage,
                path,
            } => {
                self.runtime_manager.package_input = Some(rc_core::dir_picker::display_path(&path));
                self.runtime_manager.error = None;
                true
            }
            DirPickerOutcome::Cancelled {
                target: DirPickerTarget::RuntimePackage,
            } => true,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Location, Settings};
    use rc_runtime::runtime_distribution::{
        TRUSTED_CATALOG_VERSION, TrustedRuntimeCatalog, TrustedRuntimeEntry,
    };
    use std::path::Path;

    fn model(dir: &Path) -> Model {
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.join("cfg"));
        model.runtime_discovery_override = Some(false);
        model
    }

    #[test]
    fn refresh_reports_missing_runtime_empty_versions_and_catalog_offer() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        model.bootstrap_runtime_refresh();
        let status = model.runtime_manager.status.as_ref().unwrap();
        assert!(!status.ready);
        assert_eq!(
            status.detail.as_deref(),
            Some("bootstrap.err.runtime_missing")
        );
        assert!(model.runtime_manager.versions.is_empty());
        assert!(model.runtime_manager.recommended.is_none());
        assert!(model.runtime_manager.loaded);

        // A catalog offer from another platform is not recommended for this host.
        let entry = TrustedRuntimeEntry {
            package: rc_runtime::llama_cpp::RuntimePackage {
                version: rc_runtime::llama_cpp::RUNTIME_PACKAGE_VERSION,
                name: "llama.cpp".into(),
                runtime_version: "9999".into(),
                target_os: "plan9".into(),
                target_arch: "mips".into(),
                backend: "cpu".into(),
                executable: "llama-server".into(),
                files: vec![],
                license_spdx: "MIT".into(),
                upstream_url: "https://github.com/ggml-org/llama.cpp".into(),
                notices: vec!["LICENSE".into()],
            },
            package_sha256: String::new(),
            source_url: "https://example.invalid".into(),
            source_revision: "abc".into(),
        };
        // Build a valid digest for the fixture entry by using a real manifest.
        let source = dir.path().join("pkg");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("llama-server"), b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(source.join("LICENSE"), b"MIT License").unwrap();
        let package = rc_runtime::llama_cpp::build_runtime_package(
            &source,
            rc_runtime::llama_cpp::RuntimePackageSpec {
                runtime_version: "3500".into(),
                target_os: std::env::consts::OS.into(),
                target_arch: std::env::consts::ARCH.into(),
                backend: "cpu".into(),
                executable: "llama-server".into(),
                files: vec!["llama-server".into()],
                license_spdx: "MIT".into(),
                upstream_url: "https://github.com/ggml-org/llama.cpp".into(),
                notices: vec!["LICENSE".into()],
            },
        )
        .unwrap();
        let catalog = TrustedRuntimeCatalog {
            version: TRUSTED_CATALOG_VERSION,
            entries: vec![
                entry,
                TrustedRuntimeEntry {
                    package_sha256: rc_runtime::runtime_store::runtime_package_digest(&package)
                        .unwrap(),
                    package,
                    source_url: "https://example.invalid/llama".into(),
                    source_revision: "0123456789abcdef".into(),
                },
            ],
        };
        model.runtime_catalog_override = Some(catalog);
        model.bootstrap_runtime_refresh();
        let recommended = model.runtime_manager.recommended.as_ref().unwrap();
        assert_eq!(recommended.runtime_version, "3500");
        assert_eq!(recommended.backend, "cpu");
        assert_eq!(recommended.license, "MIT");
        assert_eq!(recommended.source_revision, "0123456789abcdef");
        assert_eq!(recommended.package_sha256.len(), 64);
    }

    #[test]
    fn choosing_a_package_folder_only_fills_input_until_explicit_install() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        let package_dir = dir.path().join("package");
        std::fs::create_dir_all(&package_dir).unwrap();
        assert!(
            model.bootstrap_runtime_apply_picker_outcome(DirPickerOutcome::Chosen {
                target: DirPickerTarget::RuntimePackage,
                path: package_dir.clone(),
            })
        );
        assert_eq!(
            model.runtime_manager.package_input.as_deref(),
            Some(package_dir.to_string_lossy().as_ref())
        );
        // Selecting a folder never installs anything by itself.
        model.bootstrap_runtime_refresh();
        assert!(model.runtime_manager.versions.is_empty());
        // Installing an untrusted selected package fails without creating versions.
        model.bootstrap_runtime_install_selected();
        assert!(
            model
                .runtime_manager
                .error
                .as_deref()
                .is_some_and(|error| error.starts_with("bootstrap.err.runtime_untrusted"))
        );
        assert!(model.runtime_manager.versions.is_empty());
        // Cancelling keeps the current selection.
        assert!(
            model.bootstrap_runtime_apply_picker_outcome(DirPickerOutcome::Cancelled {
                target: DirPickerTarget::RuntimePackage,
            })
        );
        assert!(model.runtime_manager.package_input.is_some());
        // A picker opened for HF storage is not consumed by the runtime manager.
        assert!(
            !model.bootstrap_runtime_apply_picker_outcome(DirPickerOutcome::Chosen {
                target: DirPickerTarget::HfStorageAdd,
                path: package_dir,
            })
        );
    }
}
