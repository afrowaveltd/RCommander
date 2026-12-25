//! Trusted runtime package catalog and host/backend selection.
//!
//! A package's own `.rc-runtime-package.json` is untrusted input. Trust comes
//! only from this separately shipped catalog: it pins the full package manifest
//! and its manifest digest. A package whose manifest or any file differs from a
//! trusted entry is refused before installation. Release packaging produces
//! entries for this catalog and may bundle the matching package directories
//! next to the executable (`runtimes/llama.cpp/<version-id>/`).

use crate::llama_cpp::{LlamaCppError, RuntimePackage, verify_runtime_package};
use crate::runtime_store::{RUNTIME_MANIFEST_FILE, read_package_manifest, runtime_package_digest};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const TRUSTED_CATALOG_VERSION: u32 = 1;
pub const EMBEDDED_CATALOG_JSON: &str = include_str!("../trusted-runtimes.json");

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedRuntimeEntry {
    pub package: RuntimePackage,
    /// Lowercase SHA-256 of the exact trusted package manifest.
    pub package_sha256: String,
    #[serde(default)]
    pub source_url: String,
    #[serde(default)]
    pub source_revision: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedRuntimeCatalog {
    pub version: u32,
    #[serde(default)]
    pub entries: Vec<TrustedRuntimeEntry>,
}

impl Default for TrustedRuntimeCatalog {
    fn default() -> Self {
        Self::embedded()
    }
}

fn invalid(detail: &str) -> LlamaCppError {
    LlamaCppError::PackageInvalid(detail.into())
}

impl TrustedRuntimeCatalog {
    pub fn embedded() -> Self {
        Self::parse(EMBEDDED_CATALOG_JSON).unwrap_or_else(|_| Self {
            version: TRUSTED_CATALOG_VERSION,
            entries: Vec::new(),
        })
    }

    pub fn parse(json: &str) -> Result<Self, LlamaCppError> {
        let catalog: Self = serde_json::from_str(json)
            .map_err(|_| invalid("trusted runtime catalog is invalid"))?;
        if catalog.version != TRUSTED_CATALOG_VERSION {
            return Err(invalid("unsupported trusted runtime catalog version"));
        }
        for entry in &catalog.entries {
            let digest = runtime_package_digest(&entry.package)?;
            if !digest.eq_ignore_ascii_case(&entry.package_sha256) {
                return Err(invalid(
                    "trusted runtime catalog digest does not match entry",
                ));
            }
        }
        Ok(catalog)
    }

    /// Verify a prepared source directory strictly against this catalog. The
    /// manifest inside the source directory is used only to locate the matching
    /// trusted entry; installation metadata always comes from the catalog.
    pub fn verify_source(&self, source_root: &Path) -> Result<RuntimePackage, LlamaCppError> {
        let declared = read_package_manifest(source_root)?;
        let entry = self
            .entries
            .iter()
            .find(|entry| entry.package == declared)
            .ok_or_else(|| invalid("runtime package is not in the trusted catalog"))?;
        let digest = runtime_package_digest(&entry.package)?;
        if !digest.eq_ignore_ascii_case(&entry.package_sha256) {
            return Err(invalid(
                "trusted runtime catalog digest does not match entry",
            ));
        }
        verify_runtime_package(source_root, &entry.package)?;
        Ok(entry.package.clone())
    }

    /// Pick the best trusted package for the host platform and reported GPU
    /// vendors. The list is deterministic; CPU is always the last fallback.
    pub fn recommended_for_host(
        &self,
        os: &str,
        arch: &str,
        gpu_vendors: &[Option<String>],
    ) -> Option<&TrustedRuntimeEntry> {
        let candidates: Vec<&TrustedRuntimeEntry> = self
            .entries
            .iter()
            .filter(|entry| {
                entry.package.target_os.eq_ignore_ascii_case(os)
                    && entry.package.target_arch.eq_ignore_ascii_case(arch)
            })
            .collect();
        for backend in preferred_backends(os, gpu_vendors) {
            if let Some(entry) = candidates
                .iter()
                .find(|entry| entry.package.backend.eq_ignore_ascii_case(backend))
            {
                return Some(entry);
            }
        }
        candidates.first().copied()
    }
}

/// Backend preference for a host, derived only from detected GPU vendors.
pub fn preferred_backends(os: &str, gpu_vendors: &[Option<String>]) -> Vec<&'static str> {
    if os.eq_ignore_ascii_case("macos") {
        return vec!["metal", "cpu"];
    }
    let vendor_text: Vec<String> = gpu_vendors
        .iter()
        .filter_map(|vendor| vendor.clone())
        .map(|vendor| vendor.to_ascii_lowercase())
        .collect();
    let nvidia = vendor_text.iter().any(|vendor| vendor.contains("nvidia"));
    let amd = vendor_text
        .iter()
        .any(|vendor| vendor.contains("amd") || vendor.contains("radeon"));
    let any_gpu = !gpu_vendors.is_empty();
    if nvidia {
        vec!["cuda", "vulkan", "cpu"]
    } else if amd {
        vec!["rocm", "vulkan", "cpu"]
    } else if any_gpu {
        vec!["vulkan", "cpu"]
    } else {
        vec!["cpu"]
    }
}

/// Bundled package directories next to a bundled runtime root, sorted by name.
pub fn bundled_runtime_sources(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && path.join(RUNTIME_MANIFEST_FILE).is_file())
        .collect();
    paths.sort();
    paths
}

/// Default bundled runtime directory next to the application executable.
pub fn default_bundled_runtime_root() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join("runtimes").join("llama.cpp"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llama_cpp::{RuntimePackageSpec, build_runtime_package};

    #[test]
    fn portable_packages_match_the_compiled_catalog() {
        let Some(root) = std::env::var_os("RC_TEST_RUNTIME_ROOT") else {
            return;
        };
        let catalog = TrustedRuntimeCatalog::parse(EMBEDDED_CATALOG_JSON).unwrap();
        let sources = bundled_runtime_sources(Path::new(&root));
        assert_eq!(sources.len(), 2);
        let mut backends = Vec::new();
        for source in sources {
            let package = catalog.verify_source(&source).unwrap();
            assert_eq!(package.target_os, std::env::consts::OS);
            assert_eq!(package.target_arch, std::env::consts::ARCH);
            backends.push(package.backend);
        }
        backends.sort();
        assert_eq!(backends, ["cpu", "vulkan"]);
    }

    fn package_for(source: &Path, backend: &str, version: &str, payload: &[u8]) -> RuntimePackage {
        std::fs::create_dir_all(source).unwrap();
        std::fs::write(source.join("llama-server"), b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(source.join("libllama.so"), payload).unwrap();
        std::fs::write(source.join("LICENSE"), b"MIT License").unwrap();
        std::fs::write(source.join("NOTICE.md"), b"llama.cpp MIT").unwrap();
        let package = build_runtime_package(
            source,
            RuntimePackageSpec {
                runtime_version: version.into(),
                target_os: std::env::consts::OS.into(),
                target_arch: std::env::consts::ARCH.into(),
                backend: backend.into(),
                executable: "llama-server".into(),
                files: vec!["llama-server".into(), "libllama.so".into()],
                license_spdx: "MIT".into(),
                upstream_url: "https://github.com/ggml-org/llama.cpp".into(),
                notices: vec!["LICENSE".into(), "NOTICE.md".into()],
            },
        )
        .unwrap();
        std::fs::write(
            source.join(RUNTIME_MANIFEST_FILE),
            serde_json::to_vec_pretty(&package).unwrap(),
        )
        .unwrap();
        package
    }

    fn entry(package: RuntimePackage) -> TrustedRuntimeEntry {
        TrustedRuntimeEntry {
            package_sha256: runtime_package_digest(&package).unwrap(),
            package,
            source_url: "https://example.invalid/llama.cpp".into(),
            source_revision: "0123456789abcdef".into(),
        }
    }

    #[test]
    fn trust_requires_exact_manifest_and_files_from_the_separate_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("pkg");
        let package = package_for(&source, "cpu", "b3600", b"bytes");
        let catalog = TrustedRuntimeCatalog {
            version: TRUSTED_CATALOG_VERSION,
            entries: vec![entry(package.clone())],
        };
        let parsed =
            TrustedRuntimeCatalog::parse(&serde_json::to_string(&catalog).unwrap()).unwrap();
        assert_eq!(parsed.verify_source(&source).unwrap(), package);

        // A package not present in the catalog is refused even with a valid manifest.
        let other_source = dir.path().join("other");
        let other = package_for(&other_source, "cpu", "b3700", b"other");
        assert!(parsed.verify_source(&other_source).is_err());

        // Modifying a file while keeping the declared manifest is still refused.
        std::fs::write(source.join("libllama.so"), b"tampered").unwrap();
        assert!(parsed.verify_source(&source).is_err());

        // A catalog entry with a wrong digest is rejected at parse time.
        let mut bad = catalog.clone();
        bad.entries[0].package_sha256 = "a".repeat(64);
        assert!(TrustedRuntimeCatalog::parse(&serde_json::to_string(&bad).unwrap()).is_err());

        // A package with a swapped manifest cannot smuggle in new file digests.
        let mut forged = other.clone();
        forged.runtime_version = "b9999".into();
        let forged_dir = dir.path().join("forged");
        std::fs::create_dir_all(&forged_dir).unwrap();
        std::fs::write(
            forged_dir.join(RUNTIME_MANIFEST_FILE),
            serde_json::to_vec_pretty(&forged).unwrap(),
        )
        .unwrap();
        assert!(parsed.verify_source(&forged_dir).is_err());
        let _ = other;
    }

    #[test]
    fn recommendation_prefers_detected_gpu_backend_then_cpu_for_the_platform() {
        let dir = tempfile::tempdir().unwrap();
        let cpu = entry(package_for(&dir.path().join("cpu"), "cpu", "3600", b"cpu"));
        let vulkan = entry(package_for(
            &dir.path().join("vulkan"),
            "vulkan",
            "3600",
            b"vk",
        ));
        let cuda = entry(package_for(&dir.path().join("cuda"), "cuda", "3600", b"cu"));
        let catalog = TrustedRuntimeCatalog {
            version: TRUSTED_CATALOG_VERSION,
            entries: vec![cpu.clone(), vulkan.clone(), cuda.clone()],
        };
        let os = std::env::consts::OS;
        let arch = std::env::consts::ARCH;
        assert_eq!(
            catalog
                .recommended_for_host(os, arch, &[])
                .unwrap()
                .package
                .backend,
            "cpu"
        );
        assert_eq!(
            catalog
                .recommended_for_host(os, arch, &[Some("NVIDIA".into())])
                .unwrap()
                .package
                .backend,
            "cuda"
        );
        assert_eq!(
            catalog
                .recommended_for_host(os, arch, &[Some("AMD".into())])
                .unwrap()
                .package
                .backend,
            "vulkan"
        );
        assert_eq!(
            catalog
                .recommended_for_host(os, arch, &[Some("Intel".into())])
                .unwrap()
                .package
                .backend,
            "vulkan"
        );
        // Another platform never selects a package for this host.
        assert!(catalog.recommended_for_host("plan9", arch, &[]).is_none());
        // Without a GPU package, a GPU host still falls back to CPU.
        let cpu_only = TrustedRuntimeCatalog {
            version: TRUSTED_CATALOG_VERSION,
            entries: vec![cpu],
        };
        assert_eq!(
            cpu_only
                .recommended_for_host(os, arch, &[Some("NVIDIA".into())])
                .unwrap()
                .package
                .backend,
            "cpu"
        );
        assert_eq!(
            preferred_backends("macos", &[Some("Apple".into())]),
            vec!["metal", "cpu"]
        );
        let _ = vulkan;
    }

    #[test]
    fn bundled_sources_lists_only_directories_with_package_manifests() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("bundled");
        package_for(&root.join("b"), "cpu", "2", b"b");
        package_for(&root.join("a"), "cpu", "1", b"a");
        std::fs::create_dir_all(root.join("empty")).unwrap();
        std::fs::write(root.join("file.txt"), b"x").unwrap();
        let sources = bundled_runtime_sources(&root);
        let names: Vec<String> = sources
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["a", "b"]);
        assert!(bundled_runtime_sources(&dir.path().join("missing")).is_empty());
        assert_eq!(
            TrustedRuntimeCatalog::embedded().version,
            TRUSTED_CATALOG_VERSION
        );
    }
}
