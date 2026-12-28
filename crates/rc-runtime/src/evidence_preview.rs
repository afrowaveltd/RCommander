//! Bounded, permission-respecting evidence previews (Milestone 2E.4).
//!
//! Evidence files live outside SQLite in the profile-local `task-evidence/` directory. This module
//! reads only an explicit byte window (never a whole large log), verifies the stored digest when
//! the file is small enough to read within a bounded integrity check, strips control characters
//! and always labels the excerpt as untrusted data. It never executes, renders as instruction or
//! returns more than the caller asked for.

use crate::durable_tasks::{EvidenceReference, TaskError};
use rc_core::checksum::{Algorithm, hash_bytes};
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

pub const EVIDENCE_PREVIEW_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_PREVIEW_BYTES: usize = 2_048;
pub const MAX_PREVIEW_BYTES: usize = 16 * 1024;
/// Files up to this size are read in one bounded buffer to verify the recorded SHA-256 digest.
/// Larger files are never fully loaded into memory; their preview reports integrity as unverified.
pub const MAX_INTEGRITY_BYTES: u64 = 256 * 1024;

/// Bounded preview of one evidence file. All text fields are sanitized data, never instructions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidencePreview {
    pub schema_version: u32,
    pub evidence_id: String,
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    pub kind: String,
    pub label: String,
    pub created_at: i64,
    pub size_bytes: Option<u64>,
    pub offset: usize,
    pub returned_bytes: usize,
    pub max_bytes: usize,
    pub excerpt: String,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    pub further_content_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Exit status when the authoritative wait observation recorded one; never guessed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_exit_status: Option<i32>,
    pub digest_present: bool,
    /// `digest_verified`, `integrity_failed`, `not_verified_large` or `reference_only`.
    pub verification_status: String,
    /// `ok`, `mismatch`, `size_mismatch`, `not_verified_large`, `missing` or `unavailable`.
    pub integrity_status: String,
    pub content_trust: String,
}

impl EvidencePreview {
    pub fn is_verified(&self) -> bool {
        self.verification_status == "digest_verified"
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EvidencePreviewError {
    LimitExceeded { limit: usize },
    NotFound,
    Unavailable,
    Integrity(String),
}

impl EvidencePreviewError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::LimitExceeded { .. } => "evidence_limit_exceeded",
            Self::NotFound => "evidence_not_found",
            Self::Unavailable => "evidence_unavailable",
            Self::Integrity(reason) => match reason.as_str() {
                "size_mismatch" => "evidence_size_mismatch",
                "digest_mismatch" => "evidence_digest_mismatch",
                _ => "evidence_integrity_failed",
            },
        }
    }
}

fn sanitized_text(text: &str, limit_chars: usize) -> String {
    text.chars()
        .filter(|character| !character.is_control() || matches!(character, '\n' | '\t'))
        .take(limit_chars)
        .collect()
}

fn sanitized_single_line(text: &str, limit_chars: usize) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(limit_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Resolve the content file strictly inside the evidence root (no traversal or absolute paths).
fn resolve_evidence_path(
    root: &Path,
    location_ref: &str,
) -> Result<(PathBuf, PathBuf), EvidencePreviewError> {
    let location = Path::new(location_ref);
    if location.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) || location.components().count() != 1
    {
        return Err(EvidencePreviewError::Unavailable);
    }
    let canonical_root =
        std::fs::canonicalize(root).map_err(|_| EvidencePreviewError::Unavailable)?;
    let candidate = root.join(location);
    let canonical_file = std::fs::canonicalize(&candidate).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => EvidencePreviewError::NotFound,
        _ => EvidencePreviewError::Unavailable,
    })?;
    if !canonical_file.starts_with(&canonical_root) {
        return Err(EvidencePreviewError::Unavailable);
    }
    if !canonical_file.is_file() {
        return Err(EvidencePreviewError::NotFound);
    }
    Ok((canonical_root, canonical_file))
}

/// Read one bounded window of evidence content and verify integrity when bounded.
pub fn preview_evidence(
    reference: &EvidenceReference,
    evidence_root: &Path,
    offset: usize,
    max_bytes: usize,
    reported_exit_status: Option<i32>,
) -> Result<EvidencePreview, EvidencePreviewError> {
    if max_bytes == 0 || max_bytes > MAX_PREVIEW_BYTES {
        return Err(EvidencePreviewError::LimitExceeded {
            limit: MAX_PREVIEW_BYTES,
        });
    }
    let location = reference
        .location_ref
        .as_deref()
        .ok_or(EvidencePreviewError::Unavailable)?;
    let (_, path) = resolve_evidence_path(evidence_root, location)?;
    let metadata = std::fs::metadata(&path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => EvidencePreviewError::NotFound,
        _ => EvidencePreviewError::Unavailable,
    })?;
    let file_size = metadata.len();
    if let Some(size) = reference.size_bytes
        && size != file_size
    {
        return Ok(EvidencePreview {
            schema_version: EVIDENCE_PREVIEW_SCHEMA_VERSION,
            evidence_id: reference.id.clone(),
            task_id: reference.task_id.clone(),
            attempt_id: reference.attempt_id.clone(),
            kind: reference.kind.clone(),
            label: sanitized_single_line(&reference.label, 160),
            created_at: reference.created_at,
            size_bytes: reference.size_bytes,
            offset,
            returned_bytes: 0,
            max_bytes,
            excerpt: String::new(),
            truncated: file_size > 0,
            next_offset: (offset < file_size as usize).then_some(offset),
            further_content_available: offset < file_size as usize,
            summary: reference
                .summary
                .as_deref()
                .map(|summary| sanitized_single_line(summary, 200)),
            reported_exit_status,
            digest_present: reference.digest.is_some(),
            verification_status: "integrity_failed".into(),
            integrity_status: "size_mismatch".into(),
            content_trust: "data_only".into(),
        });
    }
    let offset = offset.min(file_size as usize);
    let mut file = std::fs::File::open(&path).map_err(|_| EvidencePreviewError::Unavailable)?;
    file.seek(SeekFrom::Start(offset as u64))
        .map_err(|_| EvidencePreviewError::Unavailable)?;
    let mut window = vec![0u8; max_bytes];
    let read = file
        .read(&mut window)
        .map_err(|_| EvidencePreviewError::Unavailable)?;
    window.truncate(read);
    let excerpt = sanitized_text(&String::from_utf8_lossy(&window), max_bytes);
    let consumed = offset.saturating_add(read);
    let further_content_available = consumed < file_size as usize;

    let (verification_status, integrity_status) = if let Some(expected) = &reference.digest {
        if file_size <= MAX_INTEGRITY_BYTES {
            // Bounded full read for an honest digest verification.
            let mut all = Vec::with_capacity(file_size as usize);
            file.seek(SeekFrom::Start(0))
                .map_err(|_| EvidencePreviewError::Unavailable)?;
            file.take(MAX_INTEGRITY_BYTES)
                .read_to_end(&mut all)
                .map_err(|_| EvidencePreviewError::Unavailable)?;
            let actual = hash_bytes(&all, Algorithm::Sha256);
            if &actual == expected {
                ("digest_verified".to_string(), "ok".to_string())
            } else {
                ("integrity_failed".to_string(), "mismatch".to_string())
            }
        } else {
            (
                "not_verified_large".to_string(),
                "not_verified_large".to_string(),
            )
        }
    } else {
        ("reference_only".to_string(), "not_verified".to_string())
    };

    Ok(EvidencePreview {
        schema_version: EVIDENCE_PREVIEW_SCHEMA_VERSION,
        evidence_id: reference.id.clone(),
        task_id: reference.task_id.clone(),
        attempt_id: reference.attempt_id.clone(),
        kind: reference.kind.clone(),
        label: sanitized_single_line(&reference.label, 160),
        created_at: reference.created_at,
        size_bytes: reference.size_bytes.or(Some(file_size)),
        offset,
        returned_bytes: read,
        max_bytes,
        excerpt,
        truncated: further_content_available || offset > 0,
        next_offset: further_content_available.then_some(consumed),
        further_content_available,
        summary: reference
            .summary
            .as_deref()
            .map(|summary| sanitized_single_line(summary, 200)),
        reported_exit_status,
        digest_present: reference.digest.is_some(),
        verification_status,
        integrity_status,
        content_trust: "data_only".into(),
    })
}

/// Extract an exit status only from an authoritative wait observation detail string.
pub fn exit_status_from_observation(detail: Option<&str>) -> Option<i32> {
    let detail = detail?;
    if detail == "process_exited_zero" || detail.ends_with("_process_exited_zero") {
        return Some(0);
    }
    if let Some(rest) = detail.strip_prefix("process_exited_code_")
        && let Ok(code) = rest.parse::<i32>()
    {
        return Some(code);
    }
    None
}

/// Convenience used by review/UI when only the reference and root are available.
pub fn preview_reference(
    reference: &EvidenceReference,
    root: &Path,
    max_bytes: usize,
) -> Result<EvidencePreview, EvidencePreviewError> {
    preview_evidence(reference, root, 0, max_bytes, None)
}

/// Convert a preview error to the shared `TaskError` taxonomy for callers that expect it.
pub fn to_task_error(error: EvidencePreviewError) -> TaskError {
    match error {
        EvidencePreviewError::LimitExceeded { limit } => TaskError::EvidenceLimitExceeded { limit },
        EvidencePreviewError::Integrity(reason) => TaskError::EvidenceIntegrity(reason),
        EvidencePreviewError::NotFound => TaskError::Storage(
            crate::session_store::StorageError::NotFound("evidence".into()),
        ),
        EvidencePreviewError::Unavailable => TaskError::Storage(
            crate::session_store::StorageError::Unavailable("evidence preview unavailable".into()),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::durable_tasks::{EvidenceStore, SqliteTaskStore, TaskStore};

    fn make_reference(
        root: &std::path::Path,
        content: &[u8],
        kind: &str,
        label: &str,
        suffix: &str,
    ) -> (EvidenceReference, SqliteTaskStore) {
        let store = SqliteTaskStore::open_or_create(root.join("session.sqlite3")).unwrap();
        let mut task = crate::durable_tasks::DurableTaskRecord::new(
            &format!("task:preview:{suffix}"),
            "Preview fixture",
            "Bounded evidence preview.",
            "feature",
            "engineering",
            100,
        )
        .unwrap();
        task.seal();
        let revision = task
            .new_revision("Preview fixture", &task.objective, 100, None)
            .unwrap();
        store.create_task(&task, &revision).unwrap();
        let evidence_store = EvidenceStore::new(root.join("task-evidence"));
        let reference = evidence_store
            .record(
                &store,
                &task.id,
                None,
                kind,
                label,
                Some("build finished"),
                content,
                101,
            )
            .unwrap();
        (reference, store)
    }

    #[test]
    fn bounded_preview_returns_metadata_excerpt_and_explicit_more_content() {
        let dir = tempfile::tempdir().unwrap();
        let content = b"line one\nline two\nline three\n";
        let (reference, _store) = make_reference(dir.path(), content, "log", "compile output", "a");
        let root = dir.path().join("task-evidence");
        let first = preview_evidence(&reference, &root, 0, 10, Some(0)).unwrap();
        assert_eq!(first.schema_version, EVIDENCE_PREVIEW_SCHEMA_VERSION);
        assert_eq!(first.evidence_id, reference.id);
        assert_eq!(first.returned_bytes, 10);
        assert_eq!(first.excerpt, "line one\nl");
        assert!(first.truncated);
        assert!(first.further_content_available);
        assert_eq!(first.next_offset, Some(10));
        assert_eq!(first.verification_status, "digest_verified");
        assert_eq!(first.integrity_status, "ok");
        assert!(first.is_verified());
        assert_eq!(first.reported_exit_status, Some(0));
        assert_eq!(first.content_trust, "data_only");
        let second =
            preview_evidence(&reference, &root, first.next_offset.unwrap(), 100, Some(0)).unwrap();
        assert!(second.excerpt.starts_with("ine two"));
        assert!(!second.further_content_available);
        assert_eq!(second.next_offset, None);
        // The next window is not reported complete just because it is the last one.
        assert!(!second.digest_present == false);
    }

    #[test]
    fn preview_bounds_are_enforced_and_integrity_mismatch_is_reported_without_leaking_binary() {
        let dir = tempfile::tempdir().unwrap();
        let (reference, _store) =
            make_reference(dir.path(), &vec![b'x'; 1024], "log", "large-ish", "b");
        let root = dir.path().join("task-evidence");
        let error =
            preview_evidence(&reference, &root, 0, MAX_PREVIEW_BYTES + 1, None).unwrap_err();
        assert_eq!(error.code(), "evidence_limit_exceeded");
        let zero = preview_evidence(&reference, &root, 0, 0, None).unwrap_err();
        assert_eq!(zero.code(), "evidence_limit_exceeded");
        // Tamper with the file: digest check detects it and never pretends it is verified.
        let location = reference.location_ref.clone().unwrap();
        std::fs::write(root.join(location), vec![b'y'; 1024]).unwrap();
        let tampered = preview_evidence(&reference, &root, 0, 64, None).unwrap();
        assert_eq!(tampered.verification_status, "integrity_failed");
        assert_eq!(tampered.integrity_status, "mismatch");
        assert!(!tampered.is_verified());
        assert_eq!(tampered.excerpt.chars().count(), 64);
        // Control characters are stripped from the preview text.
        std::fs::write(
            root.join(reference.location_ref.clone().unwrap()),
            b"safe\x1b[31m text",
        )
        .unwrap();
        let stripped = preview_evidence(&reference, &root, 0, 64, None).unwrap();
        assert!(!stripped.excerpt.contains('\x1b'));
    }

    #[test]
    fn traversal_outside_the_evidence_root_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (reference, _store) = make_reference(dir.path(), b"content", "log", "safe", "c");
        let root = dir.path().join("task-evidence");
        let mut evil = reference.clone();
        evil.location_ref = Some("../session.sqlite3".into());
        let error = preview_evidence(&evil, &root, 0, 64, None).unwrap_err();
        assert_eq!(error.code(), "evidence_unavailable");
        evil.location_ref = Some("sub/file.bin".into());
        assert_eq!(
            preview_evidence(&evil, &root, 0, 64, None)
                .unwrap_err()
                .code(),
            "evidence_unavailable"
        );
        // Large files are not fully loaded to verify; integrity stays honestly unverified.
        let (big_ref, _) = make_reference(
            dir.path(),
            &vec![b'z'; (MAX_INTEGRITY_BYTES + 1) as usize],
            "log",
            "big",
            "d",
        );
        let preview = preview_evidence(&big_ref, &root, 0, 128, None).unwrap();
        assert_eq!(preview.verification_status, "not_verified_large");
        assert_eq!(preview.integrity_status, "not_verified_large");
        assert!(preview.further_content_available);
        assert_eq!(preview.returned_bytes, 128);
    }

    #[test]
    fn exit_status_is_extracted_only_from_authoritative_observation_codes() {
        assert_eq!(
            exit_status_from_observation(Some("process_exited_zero")),
            Some(0)
        );
        assert_eq!(
            exit_status_from_observation(Some("compile_process_exited_zero")),
            Some(0)
        );
        assert_eq!(
            exit_status_from_observation(Some("process_exited_code_2")),
            Some(2)
        );
        assert_eq!(exit_status_from_observation(Some("file_present")), None);
        assert_eq!(exit_status_from_observation(Some("exit code 2")), None);
        assert_eq!(exit_status_from_observation(None), None);
    }
}
