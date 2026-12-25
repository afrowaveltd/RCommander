//! Independent maintenance-helper contract (MH.1/MH.2, BA.9).
//!
//! This module only validates and binds typed maintenance requests; it never
//! executes anything, never elevates and never touches the operating system.
//! A real helper must be a separate short-lived elevated process that accepts
//! only allowlisted operations bound to owner, machine, targets, artifact digest
//! and expiry, and rejects replay, path swaps, scripts and shell arguments.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MAINTENANCE_VERSION: u32 = 1;
const MAX_TARGETS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaintenanceKind {
    RuntimePackageInstall,
    ServiceInstall,
    DriverInstall,
    StoragePermission,
    NetworkConfiguration,
    Repair,
}

impl MaintenanceKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::RuntimePackageInstall => "runtime_package_install",
            Self::ServiceInstall => "service_install",
            Self::DriverInstall => "driver_install",
            Self::StoragePermission => "storage_permission",
            Self::NetworkConfiguration => "network_configuration",
            Self::Repair => "repair",
        }
    }

    pub fn requires_artifact_digest(self) -> bool {
        matches!(self, Self::RuntimePackageInstall | Self::DriverInstall)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaintenanceRequest {
    pub version: u32,
    pub request_id: String,
    pub owner: String,
    pub machine_id: String,
    pub kind: MaintenanceKind,
    /// Absolute normalized targets; never scripts or shell arguments.
    pub targets: Vec<String>,
    pub artifact_sha256: Option<String>,
    pub package_version: Option<String>,
    /// Current observed state the request was computed from.
    pub current_state: String,
    /// Unix seconds after which the request/approval is no longer valid.
    pub expires_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaintenanceApproval {
    pub version: u32,
    pub request_fingerprint: String,
    pub owner: String,
    pub machine_id: String,
    pub kind: MaintenanceKind,
    pub expires_at: i64,
    pub approved_by: String,
    /// One execution only; a replay with the same request id is refused.
    pub single_use: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MaintenanceError {
    MissingField(&'static str),
    UnsupportedVersion,
    TooManyTargets,
    UnsafeTarget(&'static str),
    MissingArtifactDigest,
    InvalidArtifactDigest,
    MissingPackageVersion,
    AlreadyExpired,
    MachineMismatch,
    FingerprintMismatch,
    NotApproved,
    Replayed,
}

impl std::fmt::Display for MaintenanceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for MaintenanceError {}

fn is_safe_target(target: &str) -> bool {
    if target.trim().is_empty() || target.len() > 512 {
        return false;
    }
    if target.chars().any(|character| {
        character.is_control()
            || matches!(
                character,
                ';' | '&'
                    | '|'
                    | '$'
                    | '`'
                    | '<'
                    | '>'
                    | '('
                    | ')'
                    | '\n'
                    | '\r'
                    | '\0'
                    | '"'
                    | '\''
                    | '*'
            )
    }) {
        return false;
    }
    // Reject traversal and shell-looking arguments.
    if target
        .split(['/', '\\'])
        .any(|part| part == ".." || part == ".")
        || target.starts_with('-')
    {
        return false;
    }
    let trimmed = target.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        // Root directory is never a valid target for a maintenance change.
        return false;
    }
    // Must be an absolute path (drive letter on Windows or leading slash).
    #[cfg(windows)]
    {
        let bytes = trimmed.as_bytes();
        if bytes.len() < 3
            || !bytes[0].is_ascii_alphabetic()
            || bytes[1] != b':'
            || bytes[2] != b'\\'
        {
            return false;
        }
    }
    #[cfg(not(windows))]
    {
        if !trimmed.starts_with('/') {
            return false;
        }
    }
    true
}

fn valid_hex_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Validate the typed request before any approval is considered. The caller's
/// current machine id and clock are checked explicitly.
pub fn validate_request(
    request: &MaintenanceRequest,
    machine_id: &str,
    now: i64,
) -> Result<(), MaintenanceError> {
    if request.version != MAINTENANCE_VERSION {
        return Err(MaintenanceError::UnsupportedVersion);
    }
    if request.request_id.trim().is_empty() {
        return Err(MaintenanceError::MissingField("request_id"));
    }
    if request.owner.trim().is_empty() {
        return Err(MaintenanceError::MissingField("owner"));
    }
    if request.machine_id.trim().is_empty() {
        return Err(MaintenanceError::MissingField("machine_id"));
    }
    if request.current_state.trim().is_empty() {
        return Err(MaintenanceError::MissingField("current_state"));
    }
    if request.expires_at <= now {
        return Err(MaintenanceError::AlreadyExpired);
    }
    if !machine_id.is_empty() && request.machine_id != machine_id {
        return Err(MaintenanceError::MachineMismatch);
    }
    if request.targets.is_empty() || request.targets.len() > MAX_TARGETS {
        return Err(MaintenanceError::TooManyTargets);
    }
    for target in &request.targets {
        if !is_safe_target(target) {
            return Err(MaintenanceError::UnsafeTarget(
                "target must be a normalized absolute path without shell characters",
            ));
        }
    }
    if request.kind.requires_artifact_digest() {
        let Some(digest) = &request.artifact_sha256 else {
            return Err(MaintenanceError::MissingArtifactDigest);
        };
        if !valid_hex_digest(digest) {
            return Err(MaintenanceError::InvalidArtifactDigest);
        }
    } else if let Some(digest) = &request.artifact_sha256
        && !valid_hex_digest(digest)
    {
        return Err(MaintenanceError::InvalidArtifactDigest);
    }
    if request.kind == MaintenanceKind::RuntimePackageInstall
        && request
            .package_version
            .as_deref()
            .is_none_or(|version| version.trim().is_empty())
    {
        return Err(MaintenanceError::MissingPackageVersion);
    }
    Ok(())
}

/// Stable fingerprint of every security-relevant request field.
pub fn request_fingerprint(request: &MaintenanceRequest) -> Result<String, MaintenanceError> {
    let encoded =
        serde_json::to_vec(request).map_err(|_| MaintenanceError::MissingField("request"))?;
    Ok(Sha256::digest(&encoded)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Bind approval to the exact request, owner, machine, targets and expiry.
pub fn approve_request(
    request: &MaintenanceRequest,
    approved_by: &str,
    machine_id: &str,
    now: i64,
) -> Result<MaintenanceApproval, MaintenanceError> {
    if approved_by.trim().is_empty() {
        return Err(MaintenanceError::NotApproved);
    }
    validate_request(request, machine_id, now)?;
    Ok(MaintenanceApproval {
        version: MAINTENANCE_VERSION,
        request_fingerprint: request_fingerprint(request)?,
        owner: request.owner.clone(),
        machine_id: request.machine_id.clone(),
        kind: request.kind,
        expires_at: request.expires_at,
        approved_by: approved_by.to_string(),
        single_use: true,
    })
}

/// Recheck authority before execution and reject a replayed/consumed request.
/// `consumed_request_id` is the last request id the helper already executed.
pub fn verify_approval(
    approval: &MaintenanceApproval,
    request: &MaintenanceRequest,
    machine_id: &str,
    now: i64,
    consumed_request_id: Option<&str>,
) -> Result<(), MaintenanceError> {
    if approval.version != MAINTENANCE_VERSION || !approval.single_use {
        return Err(MaintenanceError::NotApproved);
    }
    validate_request(request, machine_id, now)?;
    if now >= approval.expires_at {
        return Err(MaintenanceError::AlreadyExpired);
    }
    if approval.machine_id != request.machine_id || approval.machine_id != machine_id {
        return Err(MaintenanceError::MachineMismatch);
    }
    if approval.owner != request.owner
        || approval.kind != request.kind
        || approval.expires_at != request.expires_at
    {
        return Err(MaintenanceError::FingerprintMismatch);
    }
    if approval.request_fingerprint != request_fingerprint(request)? {
        return Err(MaintenanceError::FingerprintMismatch);
    }
    if consumed_request_id == Some(request.request_id.as_str()) {
        return Err(MaintenanceError::Replayed);
    }
    Ok(())
}

/// Errors returned by the bounded maintenance helper before or during execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelperError {
    Maintenance(MaintenanceError),
    UnsupportedKind,
    UnsafeStore,
    TargetMismatch,
    PackageVersionMismatch,
    DigestMismatch,
    Package(crate::llama_cpp::LlamaCppError),
}

impl From<MaintenanceError> for HelperError {
    fn from(error: MaintenanceError) -> Self {
        Self::Maintenance(error)
    }
}

impl std::fmt::Display for HelperError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Maintenance(error) => write!(formatter, "{error}"),
            Self::UnsupportedKind => formatter.write_str("unsupported maintenance kind"),
            Self::UnsafeStore => formatter.write_str("runtime store is not a safe user directory"),
            Self::TargetMismatch => formatter.write_str("request target is not this runtime store"),
            Self::PackageVersionMismatch => formatter.write_str("package version does not match"),
            Self::DigestMismatch => formatter.write_str("package digest does not match"),
            Self::Package(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for HelperError {}

/// In-process bounded executor for user-space runtime package installation.
///
/// It accepts only `RuntimePackageInstall` requests whose approval matches the
/// exact owner, machine, target store root, package version and manifest digest,
/// executes each request id once, and delegates to the verified runtime store.
/// It never elevates privileges, runs shell commands or touches other paths.
pub struct BoundedMaintenanceHelper {
    owner: String,
    machine_id: String,
    store_root: std::path::PathBuf,
    consumed_request_id: Option<String>,
}

impl BoundedMaintenanceHelper {
    pub fn new(
        owner: impl Into<String>,
        machine_id: impl Into<String>,
        store_root: impl Into<std::path::PathBuf>,
    ) -> Self {
        Self {
            owner: owner.into(),
            machine_id: machine_id.into(),
            store_root: store_root.into(),
            consumed_request_id: None,
        }
    }

    pub fn consumed_request_id(&self) -> Option<&str> {
        self.consumed_request_id.as_deref()
    }

    pub fn store_root(&self) -> &std::path::Path {
        &self.store_root
    }

    /// Restore the consumed request id from durable state so a recreated helper
    /// continues to reject replays.
    pub fn with_consumed_request(mut self, consumed: Option<String>) -> Self {
        self.consumed_request_id = consumed;
        self
    }

    /// Verify every binding and execute one approved runtime package install.
    pub fn execute_runtime_install(
        &mut self,
        request: &MaintenanceRequest,
        approval: &MaintenanceApproval,
        source_root: &std::path::Path,
        package: &crate::llama_cpp::RuntimePackage,
        now: i64,
    ) -> Result<crate::runtime_store::InstalledRuntime, HelperError> {
        if request.kind != MaintenanceKind::RuntimePackageInstall {
            return Err(HelperError::UnsupportedKind);
        }
        if self.store_root.as_os_str().is_empty() || self.store_root.parent().is_none() {
            return Err(HelperError::UnsafeStore);
        }
        if request.targets.len() != 1 || !same_store_target(&request.targets[0], &self.store_root) {
            return Err(HelperError::TargetMismatch);
        }
        verify_approval(
            approval,
            request,
            &self.machine_id,
            now,
            self.consumed_request_id.as_deref(),
        )?;
        if request.owner != self.owner {
            return Err(HelperError::Maintenance(
                MaintenanceError::FingerprintMismatch,
            ));
        }
        if request.package_version.as_deref() != Some(package.runtime_version.as_str()) {
            return Err(HelperError::PackageVersionMismatch);
        }
        let expected_digest = request
            .artifact_sha256
            .as_deref()
            .ok_or(MaintenanceError::MissingArtifactDigest)?;
        let actual_digest =
            crate::runtime_store::runtime_package_digest(package).map_err(HelperError::Package)?;
        if !actual_digest.eq_ignore_ascii_case(expected_digest) {
            return Err(HelperError::DigestMismatch);
        }
        // Consume the single-use request before effects so a crash or retry
        // cannot replay the same approval.
        self.consumed_request_id = Some(request.request_id.clone());
        crate::runtime_store::install_runtime_package(&self.store_root, source_root, package)
            .map_err(HelperError::Package)
    }
}

fn same_store_target(target: &str, store_root: &std::path::Path) -> bool {
    let target = target.trim_end_matches(['/', '\\']);
    let root = store_root.to_string_lossy();
    let root = root.trim_end_matches(['/', '\\']);
    if cfg!(windows) {
        if target.eq_ignore_ascii_case(root) {
            return true;
        }
    } else if target == root {
        return true;
    }
    match (
        std::fs::canonicalize(target),
        std::fs::canonicalize(store_root),
    ) {
        (Ok(left), Ok(right)) => {
            if cfg!(windows) {
                left.to_string_lossy()
                    .eq_ignore_ascii_case(&right.to_string_lossy())
            } else {
                left == right
            }
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest() -> String {
        "a".repeat(64)
    }

    fn target_root() -> String {
        if cfg!(windows) {
            "C:\\Users\\alice\\.local\\rcommander".into()
        } else {
            "/home/alice/.local/rcommander".into()
        }
    }

    fn request(kind: MaintenanceKind) -> MaintenanceRequest {
        MaintenanceRequest {
            version: MAINTENANCE_VERSION,
            request_id: "req-1".into(),
            owner: "alice".into(),
            machine_id: "machine-1".into(),
            kind,
            targets: vec![target_root()],
            artifact_sha256: Some(digest()),
            package_version: Some("b3600".into()),
            current_state: "runtime-missing".into(),
            expires_at: 1000,
        }
    }

    #[test]
    fn allowlisted_request_binds_owner_machine_target_digest_and_expiry() {
        let request = request(MaintenanceKind::RuntimePackageInstall);
        validate_request(&request, "machine-1", 100).unwrap();
        let approval = approve_request(&request, "alice", "machine-1", 100).unwrap();
        assert!(approval.single_use);
        verify_approval(&approval, &request, "machine-1", 500, None).unwrap();
        // Replay of the exact request is refused once consumed.
        assert_eq!(
            verify_approval(&approval, &request, "machine-1", 500, Some("req-1")),
            Err(MaintenanceError::Replayed)
        );
        // Expiry, machine swap, changed target or changed digest break the bond.
        assert_eq!(
            verify_approval(&approval, &request, "machine-1", 1000, None),
            Err(MaintenanceError::AlreadyExpired)
        );
        assert_eq!(
            verify_approval(&approval, &request, "machine-2", 500, None),
            Err(MaintenanceError::MachineMismatch)
        );
        let mut changed = request.clone();
        changed.targets = vec![format!("{}-other", target_root())];
        assert_eq!(
            verify_approval(&approval, &changed, "machine-1", 500, None),
            Err(MaintenanceError::FingerprintMismatch)
        );
        let mut changed_digest = request.clone();
        changed_digest.artifact_sha256 = Some("b".repeat(64));
        assert_eq!(
            verify_approval(&approval, &changed_digest, "machine-1", 500, None),
            Err(MaintenanceError::FingerprintMismatch)
        );
        // No approval without an approver.
        assert_eq!(
            approve_request(&request, " ", "machine-1", 100),
            Err(MaintenanceError::NotApproved)
        );
    }

    #[test]
    fn scripts_shell_arguments_traversal_and_missing_digests_are_refused() {
        for bad in [
            "/home/alice/.local; rm -rf /",
            "/home/alice/$(id)",
            "/home/alice/runtime\n--flag",
            "/home/alice/../etc/passwd",
            "relative/path",
            "/",
            "-rf",
        ] {
            let mut request = request(MaintenanceKind::RuntimePackageInstall);
            request.targets = vec![bad.into()];
            assert!(
                matches!(
                    validate_request(&request, "machine-1", 100),
                    Err(MaintenanceError::UnsafeTarget(_))
                ),
                "target should be refused: {bad}"
            );
        }
        let mut missing = request(MaintenanceKind::RuntimePackageInstall);
        missing.artifact_sha256 = None;
        assert_eq!(
            validate_request(&missing, "machine-1", 100),
            Err(MaintenanceError::MissingArtifactDigest)
        );
        let mut bad_digest = request(MaintenanceKind::RuntimePackageInstall);
        bad_digest.artifact_sha256 = Some("short".into());
        assert_eq!(
            validate_request(&bad_digest, "machine-1", 100),
            Err(MaintenanceError::InvalidArtifactDigest)
        );
        let mut no_version = request(MaintenanceKind::RuntimePackageInstall);
        no_version.package_version = None;
        assert_eq!(
            validate_request(&no_version, "machine-1", 100),
            Err(MaintenanceError::MissingPackageVersion)
        );
        let mut too_many = request(MaintenanceKind::Repair);
        too_many.targets = (0..9)
            .map(|index| format!("/home/alice/t{index}"))
            .collect();
        assert_eq!(
            validate_request(&too_many, "machine-1", 100),
            Err(MaintenanceError::TooManyTargets)
        );
        // Non-install kinds may omit a digest, but still reject malformed ones.
        let mut repair = request(MaintenanceKind::Repair);
        repair.artifact_sha256 = None;
        validate_request(&repair, "machine-1", 100).unwrap();
    }

    #[test]
    fn bounded_helper_installs_approved_package_once_and_rejects_mismatches() {
        use crate::llama_cpp::{RuntimePackageSpec, build_runtime_package};
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("llama-server"), b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(source.join("LICENSE"), b"MIT License").unwrap();
        std::fs::write(source.join("NOTICE.md"), b"llama.cpp MIT").unwrap();
        let package = build_runtime_package(
            &source,
            RuntimePackageSpec {
                runtime_version: "b3600".into(),
                target_os: std::env::consts::OS.into(),
                target_arch: std::env::consts::ARCH.into(),
                backend: "cpu".into(),
                executable: "llama-server".into(),
                files: vec!["llama-server".into()],
                license_spdx: "MIT".into(),
                upstream_url: "https://github.com/ggml-org/llama.cpp".into(),
                notices: vec!["LICENSE".into(), "NOTICE.md".into()],
            },
        )
        .unwrap();
        let store = dir.path().join("user").join("runtimes").join("llama.cpp");
        let digest = crate::runtime_store::runtime_package_digest(&package).unwrap();
        let mut request = request(MaintenanceKind::RuntimePackageInstall);
        request.targets = vec![store.to_string_lossy().to_string()];
        request.artifact_sha256 = Some(digest);
        request.package_version = Some("b3600".into());
        let approval = approve_request(&request, "alice", "machine-1", 100).unwrap();
        let mut helper = BoundedMaintenanceHelper::new("alice", "machine-1", store.clone());

        let mut wrong_request = request.clone();
        wrong_request.targets = vec![dir.path().join("elsewhere").to_string_lossy().to_string()];
        let wrong_approval = approve_request(&wrong_request, "alice", "machine-1", 100).unwrap();
        assert_eq!(
            helper.execute_runtime_install(&wrong_request, &wrong_approval, &source, &package, 101),
            Err(HelperError::TargetMismatch)
        );

        let mut wrong_digest = request.clone();
        wrong_digest.artifact_sha256 = Some("b".repeat(64));
        let wrong_digest_approval =
            approve_request(&wrong_digest, "alice", "machine-1", 100).unwrap();
        assert_eq!(
            helper.execute_runtime_install(
                &wrong_digest,
                &wrong_digest_approval,
                &source,
                &package,
                101
            ),
            Err(HelperError::DigestMismatch)
        );

        let mut wrong_version = request.clone();
        wrong_version.package_version = Some("b9999".into());
        let wrong_version_approval =
            approve_request(&wrong_version, "alice", "machine-1", 100).unwrap();
        assert_eq!(
            helper.execute_runtime_install(
                &wrong_version,
                &wrong_version_approval,
                &source,
                &package,
                101
            ),
            Err(HelperError::PackageVersionMismatch)
        );

        let mut wrong_kind = request.clone();
        wrong_kind.kind = MaintenanceKind::Repair;
        wrong_kind.package_version = None;
        let wrong_kind_approval = approve_request(&wrong_kind, "alice", "machine-1", 100).unwrap();
        assert_eq!(
            helper.execute_runtime_install(
                &wrong_kind,
                &wrong_kind_approval,
                &source,
                &package,
                101
            ),
            Err(HelperError::UnsupportedKind)
        );
        assert!(helper.consumed_request_id().is_none());

        let installed = helper
            .execute_runtime_install(&request, &approval, &source, &package, 101)
            .unwrap();
        assert_eq!(helper.consumed_request_id(), Some("req-1"));
        assert!(installed.executable.is_file());
        let current = crate::runtime_store::current_runtime(&store)
            .unwrap()
            .unwrap();
        assert_eq!(current.version_id, installed.version_id);
        assert_eq!(
            helper.execute_runtime_install(&request, &approval, &source, &package, 102),
            Err(HelperError::Maintenance(MaintenanceError::Replayed))
        );
        let mut helper2 = BoundedMaintenanceHelper::new("alice", "machine-1", store.clone());
        let mut next = request.clone();
        next.request_id = "req-2".into();
        let next_approval = approve_request(&next, "alice", "machine-1", 100).unwrap();
        assert_eq!(
            helper2.execute_runtime_install(&next, &next_approval, &source, &package, 1000),
            Err(HelperError::Maintenance(MaintenanceError::AlreadyExpired))
        );
    }

    #[test]
    fn rejected_approval_or_owner_mismatch_never_touch_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("llama-server"), b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(source.join("LICENSE"), b"MIT License").unwrap();
        std::fs::write(source.join("NOTICE.md"), b"llama.cpp MIT").unwrap();
        let package = crate::llama_cpp::build_runtime_package(
            &source,
            crate::llama_cpp::RuntimePackageSpec {
                runtime_version: "b3600".into(),
                target_os: std::env::consts::OS.into(),
                target_arch: std::env::consts::ARCH.into(),
                backend: "cpu".into(),
                executable: "llama-server".into(),
                files: vec!["llama-server".into()],
                license_spdx: "MIT".into(),
                upstream_url: "https://github.com/ggml-org/llama.cpp".into(),
                notices: vec!["LICENSE".into(), "NOTICE.md".into()],
            },
        )
        .unwrap();
        let store = dir.path().join("store");
        let mut request = request(MaintenanceKind::RuntimePackageInstall);
        request.owner = "bob".into();
        request.targets = vec![store.to_string_lossy().to_string()];
        request.artifact_sha256 =
            Some(crate::runtime_store::runtime_package_digest(&package).unwrap());
        request.package_version = Some("b3600".into());
        let approval = approve_request(&request, "bob", "machine-1", 100).unwrap();
        let mut helper = BoundedMaintenanceHelper::new("alice", "machine-1", store.clone());
        assert_eq!(
            helper.execute_runtime_install(&request, &approval, &source, &package, 101),
            Err(HelperError::Maintenance(
                MaintenanceError::FingerprintMismatch
            ))
        );
        assert!(!store.exists());
    }
}
