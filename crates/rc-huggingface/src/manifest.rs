//! HF.3 groundwork — reviewed selection manifests, path safety, license review
//! and resumable-download rules. No network or filesystem writes happen here.

use crate::hub::{FileEntry, ModelInfo};
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectionError {
    InvalidCommit,
    InvalidPath(String),
    MissingSelectedFile(String),
    IncompleteShardSet(String),
    LicenseNotAccepted,
    InsufficientSpace { needed: u64, available: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionSpec {
    pub selected_paths: Vec<String>,
    pub include_auxiliary: bool,
    pub include_projector: bool,
}

impl SelectionSpec {
    pub fn gguf_variant(path: &str, projector: Option<&str>) -> Self {
        let mut selected_paths = vec![path.to_string()];
        if let Some(projector) = projector {
            selected_paths.push(projector.to_string());
        }
        Self {
            selected_paths,
            include_auxiliary: true,
            include_projector: projector.is_some(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestFile {
    pub path: String,
    pub size: u64,
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionManifest {
    pub repo_id: String,
    pub commit: String,
    pub files: Vec<ManifestFile>,
    pub total_bytes: u64,
    pub existing_verified_bytes: u64,
    pub staging_needed_bytes: u64,
    pub license_evidence: Option<String>,
    pub terms_accepted: bool,
}

/// A commit must be an immutable resolved revision, never a moving branch/tag.
pub fn validate_commit(commit: &str) -> Result<(), SelectionError> {
    let valid =
        commit.len() >= 7 && commit.len() <= 64 && commit.bytes().all(|b| b.is_ascii_hexdigit());
    if valid {
        Ok(())
    } else {
        Err(SelectionError::InvalidCommit)
    }
}

/// Lexically validate a Hub-relative path. Backslashes, drive prefixes, absolute
/// paths, traversal and control characters are refused before touching disk.
pub fn validate_relative_path(path: &str) -> Result<PathBuf, SelectionError> {
    if path.is_empty()
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.contains('\\')
        || path.contains('\0')
        || path.chars().any(|c| c.is_control())
    {
        return Err(SelectionError::InvalidPath(path.to_string()));
    }
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        return Err(SelectionError::InvalidPath(path.to_string()));
    }
    let mut clean = PathBuf::new();
    for component in candidate.components() {
        match component {
            Component::Normal(part) if !part.is_empty() => clean.push(part),
            _ => return Err(SelectionError::InvalidPath(path.to_string())),
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(SelectionError::InvalidPath(path.to_string()));
    }
    Ok(clean)
}

/// Safe destination under `root`; rejects a final path that escapes root or
/// resolves through a symlink outside it.
pub fn safe_destination(root: &Path, relative: &str) -> Result<PathBuf, SelectionError> {
    let clean = validate_relative_path(relative)?;
    let destination = root.join(clean);
    if let (Ok(root_real), Ok(parent_real)) = (
        std::fs::canonicalize(root),
        std::fs::canonicalize(destination.parent().unwrap_or(root)),
    ) && !parent_real.starts_with(&root_real)
    {
        return Err(SelectionError::InvalidPath(relative.to_string()));
    }
    Ok(destination)
}

fn is_auxiliary(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    name == "config.json"
        || name == "tokenizer.json"
        || name == "tokenizer.model"
        || name.starts_with("tokenizer_config")
        || name.starts_with("special_tokens_map")
        || name.ends_with(".index.json")
        || name == "generation_config.json"
}

fn shard_parts(path: &str) -> Option<(String, u32, u32)> {
    let stem = path.strip_suffix(".gguf")?;
    let (left, total) = stem.rsplit_once("-of-")?;
    let (base, current) = left.rsplit_once('-')?;
    let current: u32 = current.parse().ok()?;
    let total: u32 = total.parse().ok()?;
    Some((format!("{base}.gguf"), current, total))
}

/// Build a reviewable selection manifest from exact immutable Hub metadata.
pub fn build_selection(
    model: &ModelInfo,
    spec: &SelectionSpec,
    commit: &str,
    terms_accepted: bool,
    available_bytes: Option<u64>,
) -> Result<SelectionManifest, SelectionError> {
    validate_commit(commit)?;
    if !model.sha.is_empty() && model.sha != commit {
        return Err(SelectionError::InvalidCommit);
    }
    let mut files = Vec::new();
    let mut selected = Vec::new();
    for path in &spec.selected_paths {
        validate_relative_path(path)?;
        selected.push(path.clone());
    }
    for file in &model.files {
        validate_relative_path(&file.path)?;
    }
    // Require all shards for any sharded selection.
    let mut shard_groups: std::collections::BTreeMap<(String, u32), Vec<u32>> = Default::default();
    for path in &selected {
        if let Some((base, current, total)) = shard_parts(path) {
            shard_groups.entry((base, total)).or_default().push(current);
        }
    }
    for ((base, total), have) in &shard_groups {
        if *total == 0 || have.len() as u32 != *total || (1..=*total).any(|n| !have.contains(&n)) {
            return Err(SelectionError::IncompleteShardSet(base.clone()));
        }
    }
    for path in &selected {
        let Some(entry) = model.files.iter().find(|file| &file.path == path) else {
            return Err(SelectionError::MissingSelectedFile(path.clone()));
        };
        files.push(entry.clone());
    }
    if spec.include_auxiliary {
        for entry in &model.files {
            let name = entry.path.rsplit('/').next().unwrap_or(&entry.path);
            let wanted = is_auxiliary(&entry.path)
                || (spec.include_projector && name.to_ascii_lowercase().starts_with("mmproj"));
            if wanted && !files.iter().any(|file| file.path == entry.path) {
                files.push(entry.clone());
            }
        }
    }
    if files.is_empty() {
        return Err(SelectionError::MissingSelectedFile(
            spec.selected_paths.join(","),
        ));
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let total_bytes: u64 = files.iter().map(|file| file.size).sum();
    let license_evidence = model.license.clone();
    if license_evidence.is_some() && !terms_accepted {
        return Err(SelectionError::LicenseNotAccepted);
    }
    if let Some(available) = available_bytes
        && available < total_bytes
    {
        return Err(SelectionError::InsufficientSpace {
            needed: total_bytes,
            available,
        });
    }
    Ok(SelectionManifest {
        repo_id: model.id.clone(),
        commit: commit.to_string(),
        files: files
            .into_iter()
            .map(|file| ManifestFile {
                path: file.path,
                size: file.size,
                sha256: file
                    .lfs_sha256
                    .as_deref()
                    .and_then(|oid| oid.strip_prefix("sha256:").or(Some(oid)))
                    .map(|value| value.to_string()),
            })
            .collect(),
        total_bytes,
        existing_verified_bytes: 0,
        staging_needed_bytes: total_bytes,
        license_evidence,
        terms_accepted,
    })
}

/// Account for files already present at the destination with matching size and
/// authoritative sha256. Unknown digests are never counted as verified.
pub fn verified_existing_bytes(root: &Path, manifest: &SelectionManifest) -> u64 {
    let mut verified = 0u64;
    for file in &manifest.files {
        let Ok(path) = safe_destination(root, &file.path) else {
            continue;
        };
        let Ok(metadata) = std::fs::metadata(&path) else {
            continue;
        };
        if !metadata.is_file() || metadata.len() != file.size {
            continue;
        }
        let Some(expected) = &file.sha256 else {
            continue;
        };
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let actual = hex(&Sha256::digest(&bytes));
        if actual.eq_ignore_ascii_case(expected) {
            verified += file.size;
        }
    }
    verified
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Resume is bound to immutable revision, expected length and validator (strong
/// ETag or digest). A changed value restarts from zero instead of mixing bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartialBinding {
    pub repo_id: String,
    pub commit: String,
    pub path: String,
    pub expected_len: u64,
    pub validator: Option<String>,
}

pub fn resume_allowed(existing: &PartialBinding, requested: &PartialBinding) -> bool {
    existing == requested
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeDecision {
    ResumeFrom(u64),
    RestartFromZero,
}

/// A server that ignores Range and returns 200 must restart the staging file,
/// never append the whole body to partial bytes.
pub fn range_decision(status: u16, existing_len: u64) -> RangeDecision {
    if status == 206 && existing_len > 0 {
        RangeDecision::ResumeFrom(existing_len)
    } else {
        RangeDecision::RestartFromZero
    }
}

pub fn validate_digest(expected: Option<&str>, bytes: &[u8]) -> Result<(), &'static str> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let expected = expected.strip_prefix("sha256:").unwrap_or(expected);
    if hex(&Sha256::digest(bytes)).eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err("digest mismatch")
    }
}

pub fn file_entries_fixture(files: &[(&str, u64, Option<&str>)]) -> Vec<FileEntry> {
    files
        .iter()
        .map(|(path, size, sha)| FileEntry {
            path: path.to_string(),
            size: *size,
            oid: sha.map(str::to_string),
            lfs_sha256: sha.map(str::to_string),
            lfs_size: sha.map(|_| *size),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(license: Option<&str>) -> ModelInfo {
        ModelInfo {
            id: "org/model".into(),
            sha: "0123456789abcdef".into(),
            private: false,
            gated: false,
            pipeline_tag: None,
            library_name: None,
            tags: vec![],
            downloads: 0,
            likes: 0,
            last_modified: None,
            license: license.map(str::to_string),
            base_model: None,
            files: file_entries_fixture(&[
                ("Q8_0/model-00001-of-00002.gguf", 10, Some("sha256:aa")),
                ("Q8_0/model-00002-of-00002.gguf", 20, Some("sha256:bb")),
                ("Q4_K_M/other.gguf", 99, Some("sha256:cc")),
                ("config.json", 5, None),
                ("tokenizer.json", 7, None),
                ("mmproj-f16.gguf", 3, None),
            ]),
        }
    }

    #[test]
    fn manifest_resolves_immutable_commit_includes_auxiliary_and_requires_license_review() {
        let model = model(Some("apache-2.0"));
        let spec = SelectionSpec::gguf_variant("Q8_0/model-00001-of-00002.gguf", None);
        assert!(matches!(
            build_selection(&model, &spec, "main", false, None),
            Err(SelectionError::InvalidCommit)
        ));
        let spec_all = SelectionSpec {
            selected_paths: vec![
                "Q8_0/model-00001-of-00002.gguf".into(),
                "Q8_0/model-00002-of-00002.gguf".into(),
            ],
            include_auxiliary: true,
            include_projector: true,
        };
        assert!(matches!(
            build_selection(&model, &spec_all, "0123456789abcdef", false, None),
            Err(SelectionError::LicenseNotAccepted)
        ));
        let manifest =
            build_selection(&model, &spec_all, "0123456789abcdef", true, Some(100)).unwrap();
        assert_eq!(manifest.total_bytes, 10 + 20 + 5 + 7 + 3);
        assert!(manifest.files.iter().any(|f| f.path == "config.json"));
        assert!(manifest.files.iter().any(|f| f.path == "tokenizer.json"));
        assert!(manifest.files.iter().any(|f| f.path == "mmproj-f16.gguf"));
        assert!(!manifest.files.iter().any(|f| f.path == "Q4_K_M/other.gguf"));
        assert_eq!(manifest.license_evidence.as_deref(), Some("apache-2.0"));
        assert!(matches!(
            build_selection(&model, &spec_all, "0123456789abcdef", true, Some(1)),
            Err(SelectionError::InsufficientSpace { .. })
        ));
    }

    #[test]
    fn selection_rejects_missing_shard_traversal_and_windows_paths() {
        let model = model(None);
        let spec = SelectionSpec {
            selected_paths: vec!["Q8_0/model-00001-of-00002.gguf".into()],
            include_auxiliary: false,
            include_projector: false,
        };
        assert!(matches!(
            build_selection(&model, &spec, "0123456789abcdef", false, None),
            Err(SelectionError::IncompleteShardSet(_))
        ));
        for bad in [
            "../secret",
            "a/../../b",
            "C:\\models\\x.gguf",
            "/etc/passwd",
            "a\\b",
        ] {
            assert!(validate_relative_path(bad).is_err(), "accepted {bad}");
        }
        let temp = tempfile::tempdir().unwrap();
        let _outside = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(_outside.path(), temp.path().join("link")).unwrap();
            assert!(safe_destination(temp.path(), "link/escape.gguf").is_err());
        }
        assert!(safe_destination(temp.path(), "normal/file.gguf").is_ok());
    }

    #[test]
    fn verified_existing_bytes_digest_resume_binding_and_range_rules() {
        let temp = tempfile::tempdir().unwrap();
        let manifest = SelectionManifest {
            repo_id: "org/m".into(),
            commit: "0123456789abcdef".into(),
            files: vec![
                ManifestFile {
                    path: "a.bin".into(),
                    size: 3,
                    sha256: Some(hex(&Sha256::digest(b"abc"))),
                },
                ManifestFile {
                    path: "unknown.bin".into(),
                    size: 3,
                    sha256: None,
                },
            ],
            total_bytes: 6,
            existing_verified_bytes: 0,
            staging_needed_bytes: 6,
            license_evidence: None,
            terms_accepted: false,
        };
        std::fs::write(temp.path().join("a.bin"), b"abc").unwrap();
        std::fs::write(temp.path().join("unknown.bin"), b"abc").unwrap();
        assert_eq!(verified_existing_bytes(temp.path(), &manifest), 3);
        assert!(validate_digest(manifest.files[0].sha256.as_deref(), b"abc").is_ok());
        assert!(validate_digest(manifest.files[0].sha256.as_deref(), b"abd").is_err());
        let binding = PartialBinding {
            repo_id: "org/m".into(),
            commit: "0123456789abcdef".into(),
            path: "a.bin".into(),
            expected_len: 3,
            validator: Some("etag-1".into()),
        };
        let mut changed = binding.clone();
        changed.commit = "ffffffffffffffff".into();
        assert!(resume_allowed(&binding, &binding));
        assert!(!resume_allowed(&binding, &changed));
        assert_eq!(range_decision(206, 2), RangeDecision::ResumeFrom(2));
        assert_eq!(range_decision(200, 2), RangeDecision::RestartFromZero);
    }
}
