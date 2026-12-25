//! Verified per-user runtime package store: versioned installation, atomic
//! activation, update and rollback for redistributable llama.cpp packages.
//!
//! Nothing here elevates privileges or downloads anything. Packages must pass
//! `verify_runtime_package` before a single byte is copied, installation happens
//! in a staging directory and is activated only after the installed copy verifies
//! again, and a version directory is never overwritten.

use crate::llama_cpp::{
    LlamaCppError, RUNTIME_PACKAGE_VERSION, RuntimePackage, VerifiedRuntime, verify_runtime_package,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};

pub const RUNTIME_STORE_VERSION: u32 = 1;
pub const RUNTIME_MANIFEST_FILE: &str = ".rc-runtime-package.json";
pub const RUNTIME_POINTER_FILE: &str = "runtime-pointer.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimePointer {
    pub version: u32,
    pub current: String,
    #[serde(default)]
    pub previous: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledRuntime {
    pub version_id: String,
    pub root: PathBuf,
    pub executable: PathBuf,
    pub package: RuntimePackage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeVersionInfo {
    pub version_id: String,
    pub runtime_version: String,
    pub backend: String,
    pub executable: PathBuf,
    pub active: bool,
    pub previous: bool,
}

fn invalid(detail: &str) -> LlamaCppError {
    LlamaCppError::PackageInvalid(detail.into())
}

/// Stable digest of the full package manifest (metadata and every file digest).
pub fn runtime_package_digest(package: &RuntimePackage) -> Result<String, LlamaCppError> {
    let bytes = serde_json::to_vec(package)
        .map_err(|_| invalid("package manifest could not be encoded"))?;
    Ok(Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn sanitize_part(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
                character
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(['.', '-']);
    if trimmed.is_empty() {
        "runtime".into()
    } else {
        trimmed.chars().take(48).collect()
    }
}

/// Filesystem-safe unique version id from runtime version, backend and manifest digest.
pub fn version_id(package: &RuntimePackage) -> Result<String, LlamaCppError> {
    if package.runtime_version.trim().is_empty() || package.backend.trim().is_empty() {
        return Err(invalid("runtime version or backend is empty"));
    }
    let digest = runtime_package_digest(package)?;
    Ok(format!(
        "{}-{}-{}",
        sanitize_part(&package.runtime_version),
        sanitize_part(&package.backend),
        &digest[..12]
    ))
}

fn safe_version_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 120
        && !id.contains('/')
        && !id.contains('\\')
        && Path::new(id)
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn check_store_root(store_root: &Path) -> Result<(), LlamaCppError> {
    if store_root.as_os_str().is_empty() || store_root.parent().is_none() {
        return Err(invalid("runtime store root must be a user directory"));
    }
    if store_root.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) && store_root.parent().is_none()
    {
        return Err(invalid("runtime store root is unsafe"));
    }
    Ok(())
}

fn versions_dir(store_root: &Path) -> PathBuf {
    store_root.join("versions")
}

fn pointer_path(store_root: &Path) -> PathBuf {
    store_root.join(RUNTIME_POINTER_FILE)
}

fn read_manifest(version_root: &Path) -> Result<RuntimePackage, LlamaCppError> {
    let bytes = std::fs::read(version_root.join(RUNTIME_MANIFEST_FILE))
        .map_err(|_| invalid("runtime manifest is missing"))?;
    let package: RuntimePackage =
        serde_json::from_slice(&bytes).map_err(|_| invalid("runtime manifest is invalid"))?;
    if package.version != RUNTIME_PACKAGE_VERSION {
        return Err(invalid("unsupported runtime manifest version"));
    }
    Ok(package)
}

/// Read a package manifest prepared in a source directory (download or local
/// packaging output) without copying any file.
pub fn read_package_manifest(source_root: &Path) -> Result<RuntimePackage, LlamaCppError> {
    read_manifest(source_root)
}

pub fn read_pointer(store_root: &Path) -> Result<Option<RuntimePointer>, LlamaCppError> {
    let path = pointer_path(store_root);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(invalid("runtime pointer is unreadable")),
    };
    let pointer: RuntimePointer =
        serde_json::from_slice(&bytes).map_err(|_| invalid("runtime pointer is invalid"))?;
    if pointer.version != RUNTIME_STORE_VERSION || !safe_version_id(&pointer.current) {
        return Err(invalid("runtime pointer identifies an unsafe version"));
    }
    if let Some(previous) = &pointer.previous
        && !safe_version_id(previous)
    {
        return Err(invalid(
            "runtime pointer identifies an unsafe previous version",
        ));
    }
    Ok(Some(pointer))
}

fn write_pointer_exact(store_root: &Path, pointer: &RuntimePointer) -> Result<(), LlamaCppError> {
    std::fs::create_dir_all(store_root)
        .map_err(|_| invalid("runtime store could not be created"))?;
    let bytes = serde_json::to_vec_pretty(pointer)
        .map_err(|_| invalid("runtime pointer could not be encoded"))?;
    let path = pointer_path(store_root);
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, bytes).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return Err(invalid("runtime pointer could not be written"));
    }
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return Err(invalid("runtime pointer could not be activated"));
    }
    Ok(())
}

fn activate(store_root: &Path, new_current: &str) -> Result<(), LlamaCppError> {
    if !safe_version_id(new_current) {
        return Err(invalid("unsafe runtime version id"));
    }
    let previous_pointer = read_pointer(store_root)?;
    let previous = match previous_pointer {
        Some(pointer) if pointer.current == new_current => pointer.previous,
        Some(pointer) => Some(pointer.current),
        None => None,
    };
    write_pointer_exact(
        store_root,
        &RuntimePointer {
            version: RUNTIME_STORE_VERSION,
            current: new_current.to_string(),
            previous,
        },
    )
}

fn load_version(store_root: &Path, id: &str) -> Result<InstalledRuntime, LlamaCppError> {
    if !safe_version_id(id) {
        return Err(invalid("unsafe runtime version id"));
    }
    let root = versions_dir(store_root).join(id);
    let package = read_manifest(&root)?;
    let verified = verify_runtime_package(&root, &package)?;
    Ok(InstalledRuntime {
        version_id: id.to_string(),
        root,
        executable: verified.executable_path,
        package,
    })
}

/// Install a verified package into the per-user store and activate it. The
/// source directory is verified first; the installed copy is verified again
/// before the staging directory is renamed into place.
pub fn install_runtime_package(
    store_root: &Path,
    source_root: &Path,
    package: &RuntimePackage,
) -> Result<InstalledRuntime, LlamaCppError> {
    let verified = verify_runtime_package(source_root, package)?;
    install_verified_package(store_root, &verified)
}

pub fn install_verified_package(
    store_root: &Path,
    verified: &VerifiedRuntime,
) -> Result<InstalledRuntime, LlamaCppError> {
    check_store_root(store_root)?;
    let id = version_id(&verified.package)?;
    let versions = versions_dir(store_root);
    std::fs::create_dir_all(&versions).map_err(|_| invalid("runtime store is not writable"))?;
    let target = versions.join(&id);
    if target.exists() {
        let existing = load_version(store_root, &id)?;
        if existing.package != verified.package {
            return Err(invalid(
                "runtime version already installed with different contents",
            ));
        }
        activate(store_root, &id)?;
        return Ok(existing);
    }
    let source_root = verified
        .executable_path
        .parent()
        .ok_or_else(|| invalid("package executable has no directory"))?;
    // Recover the package root from the executable path inside the source tree:
    // the executable may live in a subdirectory of the package.
    let depth = Path::new(&verified.package.executable)
        .components()
        .count()
        .saturating_sub(1);
    let mut source_root = source_root.to_path_buf();
    for _ in 0..depth {
        source_root.pop();
    }
    let source_root = source_root;
    let staging = store_root.join(format!(
        ".staging-{id}-{}-{}",
        std::process::id(),
        crate::bootstrap_agent::now_millis()
    ));
    if std::fs::create_dir_all(&staging).is_err() {
        return Err(invalid("runtime staging could not be created"));
    }
    let result = (|| -> Result<(), LlamaCppError> {
        for file in &verified.package.files {
            copy_package_file(&source_root, &staging, &file.path)?;
        }
        for notice in &verified.package.notices {
            copy_package_file(&source_root, &staging, notice)?;
        }
        let manifest_bytes = serde_json::to_vec_pretty(&verified.package)
            .map_err(|_| invalid("runtime manifest could not be encoded"))?;
        std::fs::write(staging.join(RUNTIME_MANIFEST_FILE), manifest_bytes)
            .map_err(|_| invalid("runtime manifest could not be written"))?;
        let installed_verified = verify_runtime_package(&staging, &verified.package)?;
        // On non-Unix the verification result has no executable-bit check to feed, but
        // the verification itself is still the point of this call.
        #[cfg(not(unix))]
        let _ = &installed_verified;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let metadata = std::fs::metadata(&installed_verified.executable_path)
                .map_err(|_| invalid("installed runtime executable is missing"))?;
            let mode = metadata.permissions().mode();
            if mode & 0o111 == 0 {
                std::fs::set_permissions(
                    &installed_verified.executable_path,
                    std::fs::Permissions::from_mode(mode | 0o755),
                )
                .map_err(|_| invalid("installed runtime executable is not executable"))?;
            }
        }
        match std::fs::rename(&staging, &target) {
            Ok(()) => Ok(()),
            Err(_) if target.exists() => {
                let _ = std::fs::remove_dir_all(&staging);
                let existing = load_version(store_root, &id)?;
                if existing.package == verified.package {
                    Ok(())
                } else {
                    Err(invalid(
                        "runtime version appeared concurrently with different contents",
                    ))
                }
            }
            Err(_) => Err(invalid("runtime version could not be published")),
        }
    })();
    if let Err(error) = result {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }
    activate(store_root, &id)?;
    load_version(store_root, &id)
}

fn copy_package_file(
    source_root: &Path,
    destination_root: &Path,
    relative: &str,
) -> Result<(), LlamaCppError> {
    let source = source_root.join(relative);
    let destination = destination_root.join(relative);
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|_| invalid("runtime directory could not be created"))?;
    }
    let metadata =
        std::fs::metadata(&source).map_err(|_| invalid("runtime source file is missing"))?;
    if !metadata.is_file() {
        return Err(invalid("runtime source entry is not a file"));
    }
    std::fs::copy(&source, &destination)
        .map_err(|_| invalid("runtime file could not be copied"))?;
    Ok(())
}

/// The currently active verified runtime, if any.
pub fn current_runtime(store_root: &Path) -> Result<Option<InstalledRuntime>, LlamaCppError> {
    let Some(pointer) = read_pointer(store_root)? else {
        return Ok(None);
    };
    Ok(Some(load_version(store_root, &pointer.current)?))
}

/// Switch back to the previous installed version after verifying it first.
pub fn rollback_runtime(store_root: &Path) -> Result<InstalledRuntime, LlamaCppError> {
    let pointer = read_pointer(store_root)?.ok_or_else(|| invalid("no runtime is installed"))?;
    let previous = pointer
        .previous
        .clone()
        .ok_or_else(|| invalid("no previous runtime version is available"))?;
    if previous == pointer.current {
        return Err(invalid("previous runtime version equals the current one"));
    }
    let runtime = load_version(store_root, &previous)?;
    write_pointer_exact(
        store_root,
        &RuntimePointer {
            version: RUNTIME_STORE_VERSION,
            current: previous,
            previous: Some(pointer.current),
        },
    )?;
    Ok(runtime)
}

/// Remove an installed but inactive runtime version directory. The active
/// version and the only installed version are refused; removing the previous
/// version clears the rollback pointer.
pub fn remove_runtime_version(store_root: &Path, id: &str) -> Result<(), LlamaCppError> {
    check_store_root(store_root)?;
    if !safe_version_id(id) {
        return Err(invalid("unsafe runtime version id"));
    }
    let pointer = read_pointer(store_root)?;
    if let Some(pointer) = &pointer
        && pointer.current == id
    {
        return Err(invalid("cannot remove the active runtime version"));
    }
    let directory = versions_dir(store_root).join(id);
    let metadata = std::fs::symlink_metadata(&directory)
        .map_err(|_| invalid("runtime version is not installed"))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(invalid("runtime version directory is unsafe"));
    }
    std::fs::remove_dir_all(&directory)
        .map_err(|_| invalid("runtime version could not be removed"))?;
    if let Some(mut pointer) = pointer
        && pointer.previous.as_deref() == Some(id)
    {
        pointer.previous = None;
        write_pointer_exact(store_root, &pointer)?;
    }
    Ok(())
}

/// List installed version directories with active/previous markers.
pub fn installed_versions(store_root: &Path) -> Result<Vec<RuntimeVersionInfo>, LlamaCppError> {
    let pointer = read_pointer(store_root)?;
    let versions = versions_dir(store_root);
    let entries = match std::fs::read_dir(&versions) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(invalid("runtime version directory is unreadable")),
    };
    let mut result = Vec::new();
    for entry in entries.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let Some(id) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !safe_version_id(&id) {
            continue;
        }
        let Ok(package) = read_manifest(&entry.path()) else {
            continue;
        };
        result.push(RuntimeVersionInfo {
            version_id: id.clone(),
            runtime_version: package.runtime_version.clone(),
            backend: package.backend.clone(),
            executable: entry.path().join(&package.executable),
            active: pointer.as_ref().is_some_and(|p| p.current == id),
            previous: pointer
                .as_ref()
                .is_some_and(|p| p.previous.as_deref() == Some(id.as_str())),
        });
    }
    result.sort_by(|left, right| left.version_id.cmp(&right.version_id));
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llama_cpp::{RuntimePackageSpec, build_runtime_package};

    fn write_source(root: &Path, version: &str, backend: &str, payload: &[u8]) -> RuntimePackage {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(
            root.join("llama-server"),
            b"#!/bin/sh\necho 'version: test'\nexit 0\n",
        )
        .unwrap();
        std::fs::write(root.join("libllama.so"), payload).unwrap();
        std::fs::write(root.join("LICENSE"), b"MIT License").unwrap();
        std::fs::write(root.join("THIRD_PARTY_NOTICES.md"), b"llama.cpp MIT").unwrap();
        build_runtime_package(
            root,
            RuntimePackageSpec {
                runtime_version: version.into(),
                target_os: std::env::consts::OS.into(),
                target_arch: std::env::consts::ARCH.into(),
                backend: backend.into(),
                executable: "llama-server".into(),
                files: vec!["llama-server".into(), "libllama.so".into()],
                license_spdx: "MIT".into(),
                upstream_url: "https://github.com/ggml-org/llama.cpp".into(),
                notices: vec!["LICENSE".into(), "THIRD_PARTY_NOTICES.md".into()],
            },
        )
        .unwrap()
    }

    #[test]
    fn verified_package_installs_into_user_store_and_becomes_current() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let store = dir
            .path()
            .join("profile")
            .join("runtimes")
            .join("llama.cpp");
        let package = write_source(&source, "b3600", "cpu", b"lib-v1");
        assert!(current_runtime(&store).unwrap().is_none());
        let installed = install_runtime_package(&store, &source, &package).unwrap();
        assert_eq!(installed.version_id, version_id(&package).unwrap());
        assert!(installed.executable.is_file());
        assert_eq!(
            std::fs::read(installed.root.join("libllama.so")).unwrap(),
            b"lib-v1"
        );
        assert!(installed.root.join(RUNTIME_MANIFEST_FILE).is_file());
        assert!(installed.root.join("LICENSE").is_file());
        assert!(installed.root.join("THIRD_PARTY_NOTICES.md").is_file());
        assert!(source.join("llama-server").is_file(), "source stays intact");
        let current = current_runtime(&store).unwrap().unwrap();
        assert_eq!(current.version_id, installed.version_id);
        assert_eq!(current.package, package);
        let pointer = read_pointer(&store).unwrap().unwrap();
        assert_eq!(pointer.current, installed.version_id);
        assert!(pointer.previous.is_none());
        // Installing the same verified package again is idempotent.
        let again = install_runtime_package(&store, &source, &package).unwrap();
        assert_eq!(again.version_id, installed.version_id);
        let versions = installed_versions(&store).unwrap();
        assert_eq!(versions.len(), 1);
        assert!(versions[0].active);
    }

    #[test]
    fn update_keeps_previous_version_and_rollback_switches_after_verification() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let source_v1 = dir.path().join("v1");
        let source_v2 = dir.path().join("v2");
        let v1 = install_runtime_package(
            &store,
            &source_v1,
            &write_source(&source_v1, "b3600", "cpu", b"lib-v1"),
        )
        .unwrap();
        let v2 = install_runtime_package(
            &store,
            &source_v2,
            &write_source(&source_v2, "b3700", "cpu", b"lib-v2"),
        )
        .unwrap();
        assert_ne!(v1.version_id, v2.version_id);
        let pointer = read_pointer(&store).unwrap().unwrap();
        assert_eq!(pointer.current, v2.version_id);
        assert_eq!(pointer.previous.as_deref(), Some(v1.version_id.as_str()));
        let versions = installed_versions(&store).unwrap();
        assert_eq!(versions.len(), 2);
        assert!(
            versions
                .iter()
                .any(|v| v.active && v.version_id == v2.version_id)
        );
        assert!(
            versions
                .iter()
                .any(|v| v.previous && v.version_id == v1.version_id)
        );

        let rolled = rollback_runtime(&store).unwrap();
        assert_eq!(rolled.version_id, v1.version_id);
        assert_eq!(
            std::fs::read(rolled.root.join("libllama.so")).unwrap(),
            b"lib-v1"
        );
        let pointer = read_pointer(&store).unwrap().unwrap();
        assert_eq!(pointer.current, v1.version_id);
        assert_eq!(pointer.previous.as_deref(), Some(v2.version_id.as_str()));
        let again = rollback_runtime(&store).unwrap();
        assert_eq!(again.version_id, v2.version_id);
        assert_eq!(
            std::fs::read(again.root.join("libllama.so")).unwrap(),
            b"lib-v2"
        );
    }

    #[test]
    fn tampered_source_and_corrupted_install_are_refused_without_pointer_changes() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let source = dir.path().join("source");
        let package = write_source(&source, "b3601", "cpu", b"original");
        std::fs::write(source.join("libllama.so"), b"tampered").unwrap();
        assert!(matches!(
            install_runtime_package(&store, &source, &package),
            Err(LlamaCppError::PackageInvalid(_))
        ));
        assert!(!store.join(RUNTIME_POINTER_FILE).exists());
        assert!(!versions_dir(&store).exists() || installed_versions(&store).unwrap().is_empty());

        std::fs::write(source.join("libllama.so"), b"original").unwrap();
        let installed = install_runtime_package(&store, &source, &package).unwrap();
        // Corrupting an installed file makes resolution honest instead of running it.
        std::fs::write(installed.root.join("libllama.so"), b"corrupted").unwrap();
        assert!(matches!(
            current_runtime(&store),
            Err(LlamaCppError::PackageInvalid(_))
        ));
        assert!(matches!(
            rollback_runtime(&store),
            Err(LlamaCppError::PackageInvalid(_))
        ));
        assert_eq!(
            read_pointer(&store).unwrap().unwrap().current,
            installed.version_id
        );
    }

    #[test]
    fn unsafe_store_roots_and_pointer_paths_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let package = write_source(&source, "b3602", "cpu", b"x");
        assert!(matches!(
            install_runtime_package(Path::new(""), &source, &package),
            Err(LlamaCppError::PackageInvalid(_))
        ));
        #[cfg(unix)]
        assert!(matches!(
            install_runtime_package(Path::new("/"), &source, &package),
            Err(LlamaCppError::PackageInvalid(_))
        ));
        let store = dir.path().join("store");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(
            pointer_path(&store),
            br#"{"version":1,"current":"../escape"}"#,
        )
        .unwrap();
        assert!(matches!(
            read_pointer(&store),
            Err(LlamaCppError::PackageInvalid(_))
        ));
        // Version ids sanitize path-like metadata rather than escaping the store.
        let mut odd = package.clone();
        odd.runtime_version = "../evil".into();
        let id = version_id(&odd).unwrap();
        assert!(!id.contains('/') && !id.contains(".."));
        assert!(safe_version_id(&id));
    }

    #[test]
    fn removal_refuses_active_versions_and_clears_the_previous_pointer() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let source_v1 = dir.path().join("v1");
        let source_v2 = dir.path().join("v2");
        let v1 = install_runtime_package(
            &store,
            &source_v1,
            &write_source(&source_v1, "b3600", "cpu", b"lib-v1"),
        )
        .unwrap();
        assert!(matches!(
            remove_runtime_version(&store, &v1.version_id),
            Err(LlamaCppError::PackageInvalid(_))
        ));
        assert!(v1.root.is_dir());
        let v2 = install_runtime_package(
            &store,
            &source_v2,
            &write_source(&source_v2, "b3700", "cpu", b"lib-v2"),
        )
        .unwrap();
        assert!(matches!(
            remove_runtime_version(&store, &v2.version_id),
            Err(LlamaCppError::PackageInvalid(_))
        ));
        assert!(matches!(
            remove_runtime_version(&store, "../escape"),
            Err(LlamaCppError::PackageInvalid(_))
        ));
        remove_runtime_version(&store, &v1.version_id).unwrap();
        assert!(!v1.root.exists());
        let pointer = read_pointer(&store).unwrap().unwrap();
        assert_eq!(pointer.current, v2.version_id);
        assert!(pointer.previous.is_none());
        assert_eq!(
            current_runtime(&store).unwrap().unwrap().version_id,
            v2.version_id
        );
        assert!(matches!(
            remove_runtime_version(&store, &v1.version_id),
            Err(LlamaCppError::PackageInvalid(_))
        ));
    }
}
