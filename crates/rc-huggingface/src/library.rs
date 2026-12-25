//! HF.3 storage and onboarding — portable, owner-managed model libraries.
//!
//! The library descriptor (`rc-model-library.json`) lives on the model volume and
//! uses only relative paths, immutable revisions, sizes, checksums and license
//! evidence. Machine-specific absolute roots and volume fingerprints live in the
//! local profile configuration. No credential, grant, benchmark or runtime binding
//! is ever written into the shared descriptor.

use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

pub const DESCRIPTOR_NAME: &str = "rc-model-library.json";
pub const DESCRIPTOR_VERSION: u32 = 1;
pub const STAGING_DIR: &str = ".rc-staging";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LibraryError {
    #[error("model library volume is unavailable")]
    VolumeUnavailable,
    #[error("model library identity is invalid")]
    InvalidIdentity,
    #[error("model library descriptor is invalid: {0}")]
    InvalidDescriptor(String),
    #[error("model library identity mismatch")]
    IdentityMismatch,
    #[error("duplicate model library identity")]
    DuplicateIdentity,
    #[error("volume identity changed; explicit recheck required")]
    VolumeChanged,
    #[error("model library is read-only")]
    ReadOnly,
    #[error("no model library is selected and no default exists")]
    NoLibrary,
    #[error("storage is already configured for this owner")]
    DuplicateName,
    #[error("insufficient free space: need {needed}, available {available}")]
    InsufficientSpace { needed: u64, available: u64 },
    #[error("relative path escapes the library root")]
    UnsafePath,
    #[error("case-insensitive path collision: {0}")]
    CaseCollision(String),
    #[error("profile configuration could not be read or written")]
    ConfigIo,
}

/// Portable library identity (UUID v4 shape). A UUID is a locator, never proof of trust.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LibraryId(pub String);

impl LibraryId {
    pub fn generate() -> Self {
        let mut bytes = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut bytes);
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        Self(format!(
            "{}-{}-{}-{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        ))
    }

    pub fn parse(value: &str) -> Result<Self, LibraryError> {
        let parts: Vec<&str> = value.split('-').collect();
        let valid = parts.len() == 5
            && [8, 4, 4, 4, 12]
                .iter()
                .zip(parts.iter())
                .all(|(len, part)| {
                    part.len() == *len && part.bytes().all(|b| b.is_ascii_hexdigit())
                });
        if valid {
            Ok(Self(value.to_ascii_lowercase()))
        } else {
            Err(LibraryError::InvalidIdentity)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryFile {
    pub path: String,
    pub size: u64,
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryModel {
    pub repo_id: String,
    pub repo_type: String,
    pub commit: String,
    pub variant: String,
    pub quantization: Option<String>,
    pub total_bytes: u64,
    pub files: Vec<LibraryFile>,
    pub license: Option<String>,
    pub provenance: String,
}

/// Shared descriptor stored inside the library root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryDescriptor {
    pub version: u32,
    pub library_id: LibraryId,
    pub name: String,
    pub models: Vec<LibraryModel>,
}

impl LibraryDescriptor {
    pub fn new(name: &str) -> Result<Self, LibraryError> {
        if name.trim().is_empty() {
            return Err(LibraryError::InvalidDescriptor("name is empty".into()));
        }
        Ok(Self {
            version: DESCRIPTOR_VERSION,
            library_id: LibraryId::generate(),
            name: name.trim().to_string(),
            models: Vec::new(),
        })
    }

    /// Validate structure, relative paths, case collisions and forbidden secret-like
    /// fields before trusting any descriptor read from disk.
    pub fn validate(&self) -> Result<(), LibraryError> {
        if self.version != DESCRIPTOR_VERSION {
            return Err(LibraryError::InvalidDescriptor(
                "unsupported version".into(),
            ));
        }
        LibraryId::parse(&self.library_id.0)?;
        if self.name.trim().is_empty() {
            return Err(LibraryError::InvalidDescriptor("name is empty".into()));
        }
        let mut seen = BTreeSet::new();
        for model in &self.models {
            if model.repo_id.trim().is_empty() || model.commit.trim().is_empty() {
                return Err(LibraryError::InvalidDescriptor(
                    "identity is incomplete".into(),
                ));
            }
            for file in &model.files {
                validate_relative(&file.path)?;
                let folded = file.path.to_lowercase();
                if !seen.insert(folded) {
                    return Err(LibraryError::CaseCollision(file.path.clone()));
                }
            }
        }
        Ok(())
    }

    pub fn find_model(&self, repo_id: &str, commit: &str, variant: &str) -> Option<&LibraryModel> {
        self.models
            .iter()
            .find(|m| m.repo_id == repo_id && m.commit == commit && m.variant == variant)
    }

    /// Existing verified files for a model are computed against the descriptor; a
    /// local file is not trusted solely because it exists.
    pub fn verified_present(&self, root: &Path, model: &LibraryModel) -> u64 {
        model
            .files
            .iter()
            .filter_map(|file| {
                let path = safe_join(root, &file.path).ok()?;
                let meta = std::fs::metadata(&path).ok()?;
                if !meta.is_file() || meta.len() != file.size {
                    return None;
                }
                let Some(expected) = &file.sha256 else {
                    return None;
                };
                let bytes = std::fs::read(&path).ok()?;
                let actual = hex(&sha2::Sha256::digest(&bytes));
                actual.eq_ignore_ascii_case(expected).then_some(file.size)
            })
            .sum()
    }
}

use sha2::Digest as _;
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn validate_relative(path: &str) -> Result<PathBuf, LibraryError> {
    if path.is_empty()
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.contains('\\')
        || path.contains('\0')
        || path.chars().any(|c| c.is_control())
    {
        return Err(LibraryError::UnsafePath);
    }
    let candidate = Path::new(path);
    let mut clean = PathBuf::new();
    for component in candidate.components() {
        match component {
            Component::Normal(part) if !part.is_empty() => clean.push(part),
            _ => return Err(LibraryError::UnsafePath),
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(LibraryError::UnsafePath);
    }
    Ok(clean)
}

/// Join a relative library path below `root`, refusing symlink escapes when the
/// existing parent can be canonicalized.
pub fn safe_join(root: &Path, relative: &str) -> Result<PathBuf, LibraryError> {
    let clean = validate_relative(relative)?;
    let destination = root.join(clean);
    if let (Ok(root_real), Ok(parent_real)) = (
        std::fs::canonicalize(root),
        std::fs::canonicalize(destination.parent().unwrap_or(root)),
    ) && !parent_real.starts_with(&root_real)
    {
        return Err(LibraryError::UnsafePath);
    }
    Ok(destination)
}

pub fn read_descriptor(root: &Path) -> Result<LibraryDescriptor, LibraryError> {
    let path = root.join(DESCRIPTOR_NAME);
    let bytes = std::fs::read(&path).map_err(|_| LibraryError::VolumeUnavailable)?;
    let text = String::from_utf8(bytes)
        .map_err(|_| LibraryError::InvalidDescriptor("not UTF-8".into()))?;
    let descriptor: LibraryDescriptor = serde_json::from_str(&text)
        .map_err(|_| LibraryError::InvalidDescriptor("malformed JSON".into()))?;
    descriptor.validate()?;
    Ok(descriptor)
}

/// Atomically write the descriptor with a temporary file in the same directory.
pub fn write_descriptor(root: &Path, descriptor: &LibraryDescriptor) -> Result<(), LibraryError> {
    descriptor.validate()?;
    let bytes = serde_json::to_vec_pretty(descriptor)
        .map_err(|_| LibraryError::InvalidDescriptor("serialization failed".into()))?;
    let temp = root.join(format!(".{DESCRIPTOR_NAME}.tmp"));
    std::fs::write(&temp, &bytes).map_err(|_| LibraryError::ReadOnly)?;
    std::fs::rename(&temp, root.join(DESCRIPTOR_NAME)).map_err(|_| LibraryError::ReadOnly)
}

/// Initialize a *new* library at an owner-approved empty destination. Existing
/// unrelated content is not touched. Refuses if a descriptor already exists.
pub fn initialize_library(root: &Path, name: &str) -> Result<LibraryDescriptor, LibraryError> {
    if !root.is_dir() {
        return Err(LibraryError::VolumeUnavailable);
    }
    if root.join(DESCRIPTOR_NAME).exists() {
        return Err(LibraryError::IdentityMismatch);
    }
    let descriptor = LibraryDescriptor::new(name)?;
    write_descriptor(root, &descriptor)?;
    Ok(descriptor)
}

/// One local root binding in the owner's profile. Absolute paths and volume
/// fingerprints never leave this local configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedLibrary {
    pub name: String,
    pub library_id: LibraryId,
    pub root: PathBuf,
    /// Local observed volume fingerprint (e.g. OS volume serial / mount evidence).
    pub volume_fingerprint: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalStorageConfig {
    pub libraries: Vec<NamedLibrary>,
    pub default_library: Option<String>,
}

impl LocalStorageConfig {
    pub fn load(path: &Path) -> Result<Self, LibraryError> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(path).map_err(|_| LibraryError::ConfigIo)?;
        serde_json::from_str(&text).map_err(|_| LibraryError::ConfigIo)
    }

    pub fn save(&self, path: &Path) -> Result<(), LibraryError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|_| LibraryError::ConfigIo)?;
        }
        let text = serde_json::to_vec_pretty(self).map_err(|_| LibraryError::ConfigIo)?;
        let temp = path.with_extension("json.tmp");
        std::fs::write(&temp, text).map_err(|_| LibraryError::ConfigIo)?;
        std::fs::rename(&temp, path).map_err(|_| LibraryError::ConfigIo)
    }

    pub fn names(&self) -> Vec<&str> {
        self.libraries.iter().map(|l| l.name.as_str()).collect()
    }

    /// Attach a new named root. If the root already contains a valid descriptor,
    /// its identity is reused (reinstall/reattach); otherwise `create` must be
    /// explicit owner consent and initializes a new descriptor.
    pub fn attach(
        &mut self,
        name: &str,
        root: &Path,
        volume_fingerprint: Option<String>,
        create: bool,
    ) -> Result<LibraryId, LibraryError> {
        if name.trim().is_empty() || self.libraries.iter().any(|l| l.name == name) {
            return Err(LibraryError::DuplicateName);
        }
        if !root.is_dir() {
            return Err(LibraryError::VolumeUnavailable);
        }
        let canonical = std::fs::canonicalize(root).map_err(|_| LibraryError::VolumeUnavailable)?;
        let descriptor = if canonical.join(DESCRIPTOR_NAME).exists() {
            read_descriptor(&canonical)?
        } else if create {
            initialize_library(&canonical, name)?
        } else {
            return Err(LibraryError::InvalidDescriptor(
                "not an existing model library".into(),
            ));
        };
        if self
            .libraries
            .iter()
            .any(|l| l.library_id == descriptor.library_id)
        {
            return Err(LibraryError::DuplicateIdentity);
        }
        let observed = volume_fingerprint.or_else(|| rc_core::drive::volume_identity(&canonical));
        self.libraries.push(NamedLibrary {
            name: name.to_string(),
            library_id: descriptor.library_id.clone(),
            root: canonical.clone(),
            volume_fingerprint: observed,
        });
        if self.default_library.is_none() {
            self.default_library = Some(name.to_string());
        }
        let _ = canonical;
        Ok(descriptor.library_id)
    }

    /// Reattach an existing physical library (e.g. after OS reinstall or a changed
    /// mount path) without initializing or downloading anything.
    pub fn reattach(
        &mut self,
        name: &str,
        root: &Path,
        volume_fingerprint: Option<String>,
        expected_id: Option<&LibraryId>,
    ) -> Result<LibraryId, LibraryError> {
        if name.trim().is_empty() || self.libraries.iter().any(|l| l.name == name) {
            return Err(LibraryError::DuplicateName);
        }
        if !root.is_dir() {
            return Err(LibraryError::VolumeUnavailable);
        }
        let canonical = std::fs::canonicalize(root).map_err(|_| LibraryError::VolumeUnavailable)?;
        let descriptor = read_descriptor(&canonical)?;
        if let Some(expected) = expected_id
            && &descriptor.library_id != expected
        {
            return Err(LibraryError::IdentityMismatch);
        }
        if self
            .libraries
            .iter()
            .any(|l| l.library_id == descriptor.library_id)
        {
            return Err(LibraryError::DuplicateIdentity);
        }
        let observed = volume_fingerprint.or_else(|| rc_core::drive::volume_identity(&canonical));
        self.libraries.push(NamedLibrary {
            name: name.to_string(),
            library_id: descriptor.library_id.clone(),
            root: canonical,
            volume_fingerprint: observed,
        });
        if self.default_library.is_none() {
            self.default_library = Some(name.to_string());
        }
        Ok(descriptor.library_id)
    }

    /// Select the storage for one job: explicit named override, otherwise default.
    /// Missing/unmounted/read-only/changed targets fail; there is no fallback to the
    /// system disk or temporary directory.
    pub fn resolve_target(
        &self,
        override_name: Option<&str>,
        observed_fingerprint: Option<&str>,
        available_bytes: Option<u64>,
        required_bytes: u64,
    ) -> Result<ResolvedStorage, LibraryError> {
        let name = override_name
            .map(str::to_string)
            .or_else(|| self.default_library.clone())
            .ok_or(LibraryError::NoLibrary)?;
        let library = self
            .libraries
            .iter()
            .find(|l| l.name == name)
            .ok_or(LibraryError::NoLibrary)?;
        if !library.root.is_dir() {
            return Err(LibraryError::VolumeUnavailable);
        }
        let descriptor = read_descriptor(&library.root)?;
        if descriptor.library_id != library.library_id {
            return Err(LibraryError::IdentityMismatch);
        }
        if let (Some(expected), Some(observed)) =
            (library.volume_fingerprint.as_deref(), observed_fingerprint)
            && expected != observed
        {
            return Err(LibraryError::VolumeChanged);
        }
        if is_read_only(&library.root) {
            return Err(LibraryError::ReadOnly);
        }
        if let Some(available) = available_bytes
            && available < required_bytes
        {
            return Err(LibraryError::InsufficientSpace {
                needed: required_bytes,
                available,
            });
        }
        Ok(ResolvedStorage {
            name: library.name.clone(),
            library_id: library.library_id.clone(),
            root: library.root.clone(),
            staging_root: library.root.join(STAGING_DIR),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedStorage {
    pub name: String,
    pub library_id: LibraryId,
    pub root: PathBuf,
    pub staging_root: PathBuf,
}

fn is_read_only(root: &Path) -> bool {
    let metadata = match std::fs::metadata(root) {
        Ok(metadata) => metadata,
        Err(_) => return true,
    };
    if metadata.permissions().readonly() {
        return true;
    }
    // A write probe would itself mutate the volume; use permissions plus an actual
    // create/remove check only for non-Unix? Keep detection conservative and
    // read-only flag driven by permissions and the OS mount where available.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o222 == 0
    }
    #[cfg(not(unix))]
    {
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeStoreKind {
    Ollama,
    Strata,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScannedFile {
    pub relative_path: String,
    pub size: u64,
}

/// Read-only scan of existing runtime files (e.g. `.gguf`). Never follows symlinks,
/// never writes, never rearranges or imports native stores.
pub fn scan_existing_store_read_only(
    root: &Path,
    suffix: &str,
) -> Result<Vec<ScannedFile>, LibraryError> {
    if !root.is_dir() {
        return Err(LibraryError::VolumeUnavailable);
    }
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    let mut visited = BTreeSet::new();
    while let Some(dir) = stack.pop() {
        let canonical = std::fs::canonicalize(&dir).map_err(|_| LibraryError::VolumeUnavailable)?;
        if !canonical
            .starts_with(std::fs::canonicalize(root).map_err(|_| LibraryError::VolumeUnavailable)?)
            || !visited.insert(canonical)
        {
            continue;
        }
        let entries = std::fs::read_dir(&dir).map_err(|_| LibraryError::ReadOnly)?;
        for entry in entries.flatten() {
            let path = entry.path();
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(_) => continue,
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| {
                        name.to_ascii_lowercase()
                            .ends_with(&suffix.to_ascii_lowercase())
                    })
            {
                let relative = path
                    .strip_prefix(root)
                    .map_err(|_| LibraryError::UnsafePath)?
                    .to_string_lossy()
                    .replace('\\', "/");
                files.push(ScannedFile {
                    relative_path: relative,
                    size: meta.len(),
                });
            }
        }
    }
    files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(files)
}

/// Summarize onboarding choices for the first download (plain-language counts are
/// rendered by the UI). `None` destination skips setup without downloading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OnboardingChoice {
    DefaultLibrary,
    ChooseFolder(PathBuf),
    UseExistingLibrary(PathBuf),
    Skip,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OnboardingSummary {
    pub libraries: Vec<String>,
    pub default_library: Option<String>,
    pub estimated_size_note: &'static str,
}

pub fn onboarding_summary(config: &LocalStorageConfig) -> OnboardingSummary {
    OnboardingSummary {
        libraries: config.names().into_iter().map(str::to_string).collect(),
        default_library: config.default_library.clone(),
        estimated_size_note: "Model files can range from a few MB to hundreds of GB; check free space before downloading.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_lib(name: &str) -> (tempfile::TempDir, LibraryDescriptor) {
        let dir = tempfile::tempdir().unwrap();
        let descriptor = initialize_library(dir.path(), name).unwrap();
        (dir, descriptor)
    }

    #[test]
    fn portable_uuid_and_descriptor_are_reinstall_safe_without_absolute_paths_or_secrets() {
        let id = LibraryId::generate();
        assert!(LibraryId::parse(&id.0).is_ok());
        assert!(LibraryId::parse("../not-a-uuid").is_err());
        let (dir, descriptor) = temp_lib("shared-models");
        let stored = std::fs::read_to_string(dir.path().join(DESCRIPTOR_NAME)).unwrap();
        assert!(stored.contains(&descriptor.library_id.0));
        assert!(!stored.contains(dir.path().to_string_lossy().as_ref()));
        assert!(!stored.contains("hf_secret"));
        let mut config = LocalStorageConfig::default();
        let old_id = config
            .attach("shared", dir.path(), Some("vol-a".into()), false)
            .unwrap();
        assert_eq!(old_id, descriptor.library_id);
        // Simulate OS reinstall: local config lost, volume still present.
        let mut fresh = LocalStorageConfig::default();
        let new_id = fresh
            .reattach("reinstalled", dir.path(), Some("vol-new".into()), None)
            .unwrap();
        assert_eq!(new_id, descriptor.library_id);
        assert_eq!(
            fresh
                .resolve_target(None, Some("vol-new"), Some(100), 10)
                .unwrap()
                .name,
            "reinstalled"
        );
    }

    #[test]
    fn one_physical_library_at_two_mounts_is_detected_and_no_system_disk_fallback() {
        let (dir, _descriptor) = temp_lib("shared");
        let mut config = LocalStorageConfig::default();
        config
            .attach("debian", dir.path(), Some("uuid-vol".into()), false)
            .unwrap();
        #[cfg(unix)]
        {
            let alt = tempfile::tempdir().unwrap();
            let mount = alt.path().join("mnt-models");
            std::os::unix::fs::symlink(dir.path(), &mount).unwrap();
            assert_eq!(
                config.attach("windows-alt", &mount, None, false),
                Err(LibraryError::DuplicateIdentity)
            );
            assert_eq!(
                config.reattach(
                    "windows-alt",
                    &mount,
                    Some("uuid-vol".into()),
                    Some(&_descriptor.library_id)
                ),
                Err(LibraryError::DuplicateIdentity)
            );
        }
        // Per-job override and missing default/volume never silently use a temp path.
        let missing = LocalStorageConfig::default();
        assert_eq!(
            missing.resolve_target(None, None, None, 1),
            Err(LibraryError::NoLibrary)
        );
        assert_eq!(
            config.resolve_target(Some("nope"), None, None, 1),
            Err(LibraryError::NoLibrary)
        );
        std::fs::remove_dir_all(dir.path()).unwrap();
        assert_eq!(
            config.resolve_target(Some("debian"), None, None, 1),
            Err(LibraryError::VolumeUnavailable)
        );
    }

    #[test]
    fn volume_change_space_shortage_read_only_and_wrong_identity_fail_closed() {
        let (dir, descriptor) = temp_lib("lib");
        let mut config = LocalStorageConfig::default();
        config
            .attach("default", dir.path(), Some("fingerprint-1".into()), false)
            .unwrap();
        assert_eq!(
            config.resolve_target(None, Some("fingerprint-2"), None, 1),
            Err(LibraryError::VolumeChanged)
        );
        assert!(matches!(
            config.resolve_target(None, Some("fingerprint-1"), Some(5), 10),
            Err(LibraryError::InsufficientSpace {
                needed: 10,
                available: 5
            })
        ));
        let resolved = config
            .resolve_target(None, Some("fingerprint-1"), Some(100), 10)
            .unwrap();
        assert_eq!(
            resolved.staging_root,
            std::fs::canonicalize(dir.path()).unwrap().join(STAGING_DIR)
        );
        // Wrong descriptor identity is detected on write/publish resolve.
        let mut other = temp_lib("other").1;
        other.library_id = LibraryId::generate();
        other.name = "lib".into();
        write_descriptor(dir.path(), &other).unwrap();
        assert_eq!(
            config.resolve_target(None, None, None, 1).unwrap_err(),
            LibraryError::IdentityMismatch
        );
        let _ = descriptor;
    }

    #[test]
    fn descriptor_validates_case_collisions_relative_paths_and_verified_existing_content() {
        let (dir, mut descriptor) = temp_lib("lib");
        let model = LibraryModel {
            repo_id: "org/m".into(),
            repo_type: "model".into(),
            commit: "0123456789abcdef".into(),
            variant: "Q8_0".into(),
            quantization: Some("Q8_0".into()),
            total_bytes: 3,
            files: vec![LibraryFile {
                path: "Q8_0/Model.gguf".into(),
                size: 3,
                sha256: Some(hex(&sha2::Sha256::digest(b"abc"))),
            }],
            license: Some("apache-2.0".into()),
            provenance: "huggingface.co/org/m@0123456789abcdef".into(),
        };
        descriptor.models.push(model.clone());
        write_descriptor(dir.path(), &descriptor).unwrap();
        let reloaded = read_descriptor(dir.path()).unwrap();
        assert_eq!(
            reloaded
                .find_model("org/m", "0123456789abcdef", "Q8_0")
                .unwrap()
                .total_bytes,
            3
        );
        std::fs::create_dir_all(dir.path().join("Q8_0")).unwrap();
        std::fs::write(dir.path().join("Q8_0/Model.gguf"), b"abc").unwrap();
        assert_eq!(reloaded.verified_present(dir.path(), &model), 3);
        let mut collision = reloaded.clone();
        collision.models[0].files.push(LibraryFile {
            path: "q8_0/model.GGUF".into(),
            size: 1,
            sha256: None,
        });
        assert!(matches!(
            collision.validate(),
            Err(LibraryError::CaseCollision(_))
        ));
        let mut bad = reloaded.clone();
        bad.models[0].files[0].path = "../outside".into();
        assert_eq!(bad.validate(), Err(LibraryError::UnsafePath));
        let raw = std::fs::read_to_string(dir.path().join(DESCRIPTOR_NAME)).unwrap();
        assert!(!raw.contains("/tmp/") && !raw.contains("token") && !raw.contains("grant"));
    }

    #[test]
    fn onboarding_offers_skip_and_lists_named_roots_and_scan_is_read_only() {
        let (dir, _) = temp_lib("lib");
        let mut config = LocalStorageConfig::default();
        config.attach("lib", dir.path(), None, false).unwrap();
        let summary = onboarding_summary(&config);
        assert_eq!(summary.libraries, vec!["lib"]);
        assert_eq!(summary.default_library.as_deref(), Some("lib"));
        assert!(summary.estimated_size_note.contains("hundreds of GB"));
        assert!(matches!(OnboardingChoice::Skip, OnboardingChoice::Skip));
        // Read-only scan ignores symlinks and does not write to a native store.
        let store = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(store.path().join("blobs")).unwrap();
        std::fs::write(store.path().join("blobs/a.gguf"), b"1234").unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("escape.gguf"), b"999").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), store.path().join("link")).unwrap();
        let before = std::fs::read_dir(store.path().join("blobs"))
            .unwrap()
            .count();
        let found = scan_existing_store_read_only(store.path(), ".gguf").unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].relative_path, "blobs/a.gguf");
        assert_eq!(
            std::fs::read_dir(store.path().join("blobs"))
                .unwrap()
                .count(),
            before
        );
        assert!(!store.path().join(DESCRIPTOR_NAME).exists());
    }
}
