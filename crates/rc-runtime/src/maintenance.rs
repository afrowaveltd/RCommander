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
}
