//! Versioned, bounded configuration history with recovery and selective rollback.
//!
//! The ordinary `settings.toml` write replaces the previous file, so an invalid or
//! interrupted write (crash, full disk, concurrent editor) could lose the owner's whole
//! configuration. This module adds a small, explicit history next to the settings file:
//!
//! * every successful save first records the **previous valid** configuration as a numbered,
//!   digest-verified backup, together with when it was superseded and by which change
//!   origin (`settings.auto`, `cli.config.apply:<step>`, `rollback`, ...);
//! * backups are sanitized `Settings` TOML, which never contains credentials (passwords are
//!   excluded from serialization), so the history cannot leak secret values;
//! * the main file is written through the shared validated atomic replacement;
//! * a caller can pass the digest it loaded as a **stale-write guard**: if another process or
//!   editor changed the file in the meantime, the save is refused instead of overwriting;
//! * loading a corrupt settings file recovers the newest valid backup, keeps a redacted copy
//!   of the corrupt file for inspection and reports exactly what happened;
//! * the history is bounded by a retention limit (oldest entries are pruned);
//! * previous versions can be inspected (changed top-level leaf keys) and rolled back
//!   entirely or per key.
//!
//! The history directory is `<profile>/settings-history/` with `history.json` as its index.

use crate::atomic_file::{self, AtomicWriteError, StoreLock};
use crate::checksum::{Algorithm, hash_bytes};
use crate::config::Settings;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Directory inside the profile that holds versioned settings backups.
pub const HISTORY_DIRECTORY: &str = "settings-history";
/// Schema version of the history index.
pub const HISTORY_SCHEMA: u32 = 1;
/// Default number of previous versions kept.
pub const DEFAULT_RETENTION: usize = 12;
const INDEX_FILE: &str = "history.json";

/// Why a history operation failed.
#[derive(Debug)]
pub enum HistoryError {
    Io(std::io::Error),
    Atomic(AtomicWriteError),
    Invalid(String),
    /// The file on disk no longer matches the baseline the caller loaded.
    Stale {
        expected: Option<String>,
        actual: Option<String>,
    },
    /// The existing settings file is not valid TOML; saving over it would destroy evidence.
    CorruptExisting(PathBuf),
    UnknownVersion(u32),
    UnknownKey(String),
}

impl std::fmt::Display for HistoryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HistoryError::Io(error) => write!(formatter, "settings history I/O error: {error}"),
            HistoryError::Atomic(error) => write!(formatter, "settings write failed: {error}"),
            HistoryError::Invalid(reason) => {
                write!(formatter, "settings history invalid: {reason}")
            }
            HistoryError::Stale { expected, actual } => write!(
                formatter,
                "settings file changed since it was loaded (expected {}, found {})",
                expected.as_deref().unwrap_or("none"),
                actual.as_deref().unwrap_or("missing")
            ),
            HistoryError::CorruptExisting(path) => write!(
                formatter,
                "existing settings file {} is corrupt; recover or inspect it first",
                path.display()
            ),
            HistoryError::UnknownVersion(version) => {
                write!(formatter, "no settings history version {version}")
            }
            HistoryError::UnknownKey(key) => {
                write!(
                    formatter,
                    "key `{key}` does not exist in the selected history version"
                )
            }
        }
    }
}

impl std::error::Error for HistoryError {}

impl From<std::io::Error> for HistoryError {
    fn from(error: std::io::Error) -> Self {
        HistoryError::Io(error)
    }
}

impl From<AtomicWriteError> for HistoryError {
    fn from(error: AtomicWriteError) -> Self {
        HistoryError::Atomic(error)
    }
}

/// One archived previous configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// Monotonic version number (1 is the oldest kept backup).
    pub version: u32,
    /// When this version was superseded, Unix seconds.
    pub created_unix: i64,
    /// Change origin that replaced this version (for example `settings.auto`).
    pub origin: String,
    /// SHA-256 of the stored (sanitized) backup bytes.
    pub digest: String,
    /// SHA-256 of the raw file bytes this backup was made from, when known.
    #[serde(default)]
    pub source_digest: Option<String>,
    /// Size of the stored backup in bytes.
    pub bytes: u64,
    /// Free-form note, e.g. the configuration step that was applied.
    #[serde(default)]
    pub note: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct HistoryIndex {
    schema_version: u32,
    entries: Vec<HistoryEntry>,
}

/// What replaced the settings file on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveReceipt {
    /// Digest of the newly written settings file.
    pub digest: String,
    /// Backup version created for the replaced file, if there was one.
    pub backup_version: Option<u32>,
    /// Backups removed by retention.
    pub pruned: Vec<u32>,
}

/// Where a loaded configuration came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadSource {
    /// The settings file parsed normally.
    File,
    /// The settings file was missing; defaults are returned.
    Missing,
    /// The settings file was invalid and the newest valid backup was restored.
    Recovered {
        version: u32,
        origin: String,
        /// Path of the redacted copy of the corrupt file kept for inspection.
        corrupt_copy: Option<PathBuf>,
    },
    /// The settings file was invalid and no valid backup exists; defaults are offered but the
    /// file on disk was not modified.
    Unrecoverable { problem: String },
}

/// A configuration load plus a report of what had to be done to obtain it.
#[derive(Clone, Debug)]
pub struct LoadedSettings {
    pub settings: Settings,
    pub source: LoadSource,
    /// Digest of the file now on disk (after any recovery), or `None` when absent.
    pub digest: Option<String>,
}

/// Bounded versioned history for one profile's settings file.
#[derive(Clone, Debug)]
pub struct SettingsHistory {
    directory: PathBuf,
    retention: usize,
}

impl SettingsHistory {
    /// History stored inside `<profile>/settings-history`.
    pub fn in_profile(profile_dir: &Path) -> Self {
        Self {
            directory: profile_dir.join(HISTORY_DIRECTORY),
            retention: DEFAULT_RETENTION,
        }
    }

    /// Override the retention limit (kept entries). At least one entry is always kept.
    pub fn with_retention(mut self, retention: usize) -> Self {
        self.retention = retention.max(1);
        self
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn retention(&self) -> usize {
        self.retention
    }

    /// Save `settings` to `path`, recording the previous valid file as a history version.
    ///
    /// `expected_digest` is the digest the caller loaded (or last wrote). If the file on disk
    /// no longer matches it, nothing is written and [`HistoryError::Stale`] is returned. A
    /// missing file matches only `None`. An invalid existing file is never overwritten.
    pub fn save(
        &self,
        path: &Path,
        settings: &Settings,
        origin: &str,
        now_unix: i64,
        expected_digest: Option<&str>,
    ) -> Result<SaveReceipt, HistoryError> {
        let _lock = StoreLock::acquire(path)?;
        let existing = atomic_file::read_existing(path)?;
        let actual_digest = existing
            .as_ref()
            .map(|bytes| hash_bytes(bytes, Algorithm::Sha256));
        if expected_digest != actual_digest.as_deref() {
            return Err(HistoryError::Stale {
                expected: expected_digest.map(str::to_string),
                actual: actual_digest,
            });
        }
        let text = settings
            .to_toml()
            .map_err(|error| HistoryError::Invalid(error.to_string()))?;
        // Validate the exact bytes before anything is written.
        Settings::from_toml(&text).map_err(|error| HistoryError::Invalid(error.to_string()))?;
        let new_bytes = text.into_bytes();
        let new_digest = hash_bytes(&new_bytes, Algorithm::Sha256);

        let mut backup_version = None;
        if let Some(existing_bytes) = existing {
            let Some(previous) = parse_valid(&existing_bytes) else {
                return Err(HistoryError::CorruptExisting(path.to_path_buf()));
            };
            // Store the sanitized serialization, never the raw file: legacy credentials in an
            // older file must not be copied into the history.
            let sanitized = previous
                .to_toml()
                .map_err(|error| HistoryError::Invalid(error.to_string()))?;
            let backup_digest = hash_bytes(sanitized.as_bytes(), Algorithm::Sha256);
            // Avoid a duplicate entry when the file content equals the sanitized previous form
            // already stored as the newest backup.
            let entries = self.entries();
            let duplicate = entries.first().is_some_and(|entry| {
                entry.digest == backup_digest && entry.source_digest == actual_digest
            });
            if !duplicate && sanitized.as_bytes() != new_bytes.as_slice() {
                backup_version = Some(self.record_backup(
                    &sanitized,
                    &backup_digest,
                    actual_digest.clone(),
                    origin,
                    now_unix,
                )?);
            }
        }

        atomic_file::write_validated_atomic(path, &new_bytes, |bytes| {
            let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
            Settings::from_toml(text)
                .map(|_| ())
                .map_err(|error| error.to_string())
        })?;
        let pruned = self.prune()?;
        Ok(SaveReceipt {
            digest: new_digest,
            backup_version,
            pruned,
        })
    }

    /// Write a settings file that does not exist yet (no history entry is needed).
    ///
    /// An existing file is never replaced: callers that need recovery use [`Self::save`].
    pub fn initialize_file(&self, path: &Path, settings: &Settings) -> Result<bool, HistoryError> {
        if atomic_file::read_existing(path)?.is_some() {
            return Ok(false);
        }
        let text = settings
            .to_toml()
            .map_err(|error| HistoryError::Invalid(error.to_string()))?;
        atomic_file::write_validated_atomic(path, text.as_bytes(), |bytes| {
            let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
            Settings::from_toml(text)
                .map(|_| ())
                .map_err(|error| error.to_string())
        })?;
        Ok(true)
    }

    /// Load settings and recover from an invalid or interrupted write when possible.
    pub fn load_or_recover(&self, path: &Path) -> LoadedSettings {
        match atomic_file::read_existing(path) {
            Ok(None) => LoadedSettings {
                settings: Settings::default(),
                source: LoadSource::Missing,
                digest: None,
            },
            Ok(Some(bytes)) => {
                if let Some(settings) = parse_valid(&bytes) {
                    return LoadedSettings {
                        settings,
                        source: LoadSource::File,
                        digest: Some(hash_bytes(&bytes, Algorithm::Sha256)),
                    };
                }
                self.recover_corrupt(path, &bytes)
            }
            Err(error) => self
                .recover_corrupt(path, &[])
                .with_problem(format!("settings file could not be read: {error}")),
        }
    }

    fn recover_corrupt(&self, path: &Path, corrupt_bytes: &[u8]) -> LoadedSettings {
        let corrupt_copy = self.preserve_redacted_corrupt(corrupt_bytes);
        for entry in self.entries() {
            let Some(settings) = self.load_entry_settings(&entry) else {
                continue;
            };
            let text = match settings.to_toml() {
                Ok(text) => text,
                Err(error) => {
                    return LoadedSettings {
                        settings: Settings::default(),
                        source: LoadSource::Unrecoverable {
                            problem: format!(
                                "backup {} is not serializable: {error}",
                                entry.version
                            ),
                        },
                        digest: None,
                    };
                }
            };
            match atomic_file::write_validated_atomic(path, text.as_bytes(), |bytes| {
                let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
                Settings::from_toml(text)
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            }) {
                Ok(()) => {
                    return LoadedSettings {
                        settings,
                        source: LoadSource::Recovered {
                            version: entry.version,
                            origin: entry.origin.clone(),
                            corrupt_copy,
                        },
                        digest: Some(hash_bytes(text.as_bytes(), Algorithm::Sha256)),
                    };
                }
                Err(error) => {
                    return LoadedSettings {
                        settings: Settings::default(),
                        source: LoadSource::Unrecoverable {
                            problem: format!("could not install recovered backup: {error}"),
                        },
                        digest: None,
                    };
                }
            }
        }
        LoadedSettings {
            settings: Settings::default(),
            source: LoadSource::Unrecoverable {
                problem: "settings file is invalid and no valid backup exists".into(),
            },
            digest: None,
        }
    }

    /// Keep a copy of a corrupt settings file with credential-looking lines redacted.
    fn preserve_redacted_corrupt(&self, bytes: &[u8]) -> Option<PathBuf> {
        if bytes.is_empty() {
            return None;
        }
        let text = String::from_utf8_lossy(bytes);
        let redacted: String = text
            .lines()
            .map(|line| {
                let lower = line.to_ascii_lowercase();
                let key = lower.split('=').next().unwrap_or_default();
                if lower.contains('=')
                    && ["password", "passwd", "secret", "token", "api_key", "apikey"]
                        .iter()
                        .any(|needle| key.trim().ends_with(needle))
                {
                    format!("{} = \"[redacted]\"", key.trim())
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let mut target = self.directory.join(format!("corrupt-{stamp}.toml"));
        let mut counter = 0u32;
        while target.exists() && counter < 1000 {
            counter += 1;
            target = self
                .directory
                .join(format!("corrupt-{stamp}-{counter}.toml"));
        }
        if atomic_file::write_validated_atomic(&target, redacted.as_bytes(), |_| Ok(())).is_ok() {
            Some(target)
        } else {
            None
        }
    }

    /// Every stored version, newest first. Entries whose file or digest is damaged are still
    /// listed so an operator can see them, and [`Self::verify_entry`] reports the damage.
    pub fn entries(&self) -> Vec<HistoryEntry> {
        let Some(index) = self.read_index() else {
            return self.scan_orphan_backups();
        };
        let mut entries = index.entries;
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.version));
        entries
    }

    /// True when the stored backup file exists and still matches its recorded digest.
    pub fn verify_entry(&self, entry: &HistoryEntry) -> bool {
        let path = self.backup_path(entry.version);
        let Ok(bytes) = std::fs::read(&path) else {
            return false;
        };
        hash_bytes(&bytes, Algorithm::Sha256) == entry.digest
    }

    /// Read one stored version after verifying its digest.
    pub fn load_version(&self, version: u32) -> Result<(Settings, HistoryEntry), HistoryError> {
        let entry = self
            .entries()
            .into_iter()
            .find(|entry| entry.version == version)
            .ok_or(HistoryError::UnknownVersion(version))?;
        let path = self.backup_path(version);
        let bytes = std::fs::read(&path).map_err(HistoryError::Io)?;
        if hash_bytes(&bytes, Algorithm::Sha256) != entry.digest {
            return Err(HistoryError::Invalid(format!(
                "history version {version} failed its digest check"
            )));
        }
        let text = std::str::from_utf8(&bytes)
            .map_err(|error| HistoryError::Invalid(error.to_string()))?;
        let settings =
            Settings::from_toml(text).map_err(|error| HistoryError::Invalid(error.to_string()))?;
        Ok((settings, entry))
    }

    /// Leaf keys that differ between a stored version and `current`, e.g. `fonts.ai.text_size`.
    pub fn changed_keys(
        &self,
        version: u32,
        current: &Settings,
    ) -> Result<Vec<String>, HistoryError> {
        let (backup, _) = self.load_version(version)?;
        Ok(diff_keys(&backup, current))
    }

    /// Roll back only the listed leaf keys from a stored version.
    ///
    /// The current file is recorded as a new history version before the replacement (with
    /// origin `rollback:<origin>`), and the stale-write guard uses the current file digest.
    pub fn restore_keys(
        &self,
        path: &Path,
        version: u32,
        keys: &[String],
        origin: &str,
        now_unix: i64,
    ) -> Result<SaveReceipt, HistoryError> {
        let (backup, _) = self.load_version(version)?;
        let existing = atomic_file::read_existing(path)?
            .ok_or_else(|| HistoryError::Invalid("settings file is missing".into()))?;
        let current_digest = hash_bytes(&existing, Algorithm::Sha256);
        let current = parse_valid(&existing)
            .ok_or_else(|| HistoryError::CorruptExisting(path.to_path_buf()))?;
        let mut target = current.clone();
        for key in keys {
            apply_key(&mut target, &backup, key)?;
        }
        self.save(
            path,
            &target,
            &format!("rollback:{origin}"),
            now_unix,
            Some(&current_digest),
        )
    }

    /// Roll back the whole configuration to a stored version.
    pub fn restore_version(
        &self,
        path: &Path,
        version: u32,
        origin: &str,
        now_unix: i64,
    ) -> Result<SaveReceipt, HistoryError> {
        let (backup, _) = self.load_version(version)?;
        let existing = atomic_file::read_existing(path)?;
        let current_digest = existing
            .as_ref()
            .map(|bytes| hash_bytes(bytes, Algorithm::Sha256));
        self.save(
            path,
            &backup,
            &format!("rollback:{origin}"),
            now_unix,
            current_digest.as_deref(),
        )
    }

    fn backup_path(&self, version: u32) -> PathBuf {
        self.directory.join(format!("v{version:06}.toml"))
    }

    fn record_backup(
        &self,
        sanitized: &str,
        digest: &str,
        source_digest: Option<String>,
        origin: &str,
        now_unix: i64,
    ) -> Result<u32, HistoryError> {
        std::fs::create_dir_all(&self.directory)?;
        let mut index = self.read_index_or_empty();
        let version = index
            .entries
            .iter()
            .map(|entry| entry.version)
            .max()
            .unwrap_or(0)
            + 1;
        let path = self.backup_path(version);
        atomic_file::write_validated_atomic(&path, sanitized.as_bytes(), |bytes| {
            let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
            Settings::from_toml(text)
                .map(|_| ())
                .map_err(|error| error.to_string())
        })?;
        index.schema_version = HISTORY_SCHEMA;
        index.entries.push(HistoryEntry {
            version,
            created_unix: now_unix,
            origin: origin.to_string(),
            digest: digest.to_string(),
            source_digest,
            bytes: sanitized.len() as u64,
            note: String::new(),
        });
        self.write_index(&index)?;
        Ok(version)
    }

    fn prune(&self) -> Result<Vec<u32>, HistoryError> {
        let mut index = self.read_index_or_empty();
        if index.entries.len() <= self.retention {
            return Ok(Vec::new());
        }
        index.entries.sort_by_key(|entry| entry.version);
        let excess = index.entries.len() - self.retention;
        let removed: Vec<HistoryEntry> = index.entries.drain(..excess).collect();
        self.write_index(&index)?;
        let mut versions = Vec::new();
        for entry in removed {
            let path = self.backup_path(entry.version);
            let _ = std::fs::remove_file(&path);
            versions.push(entry.version);
        }
        Ok(versions)
    }

    fn read_index(&self) -> Option<HistoryIndex> {
        let text = std::fs::read_to_string(self.directory.join(INDEX_FILE)).ok()?;
        let index: HistoryIndex = serde_json::from_str(&text).ok()?;
        (index.schema_version == HISTORY_SCHEMA).then_some(index)
    }

    fn read_index_or_empty(&self) -> HistoryIndex {
        self.read_index().unwrap_or(HistoryIndex {
            schema_version: HISTORY_SCHEMA,
            entries: Vec::new(),
        })
    }

    fn write_index(&self, index: &HistoryIndex) -> Result<(), HistoryError> {
        std::fs::create_dir_all(&self.directory)?;
        let bytes = serde_json::to_vec_pretty(index)
            .map_err(|error| HistoryError::Invalid(error.to_string()))?;
        atomic_file::write_validated_atomic(&self.directory.join(INDEX_FILE), &bytes, |bytes| {
            serde_json::from_slice::<HistoryIndex>(bytes)
                .map(|_| ())
                .map_err(|error| error.to_string())
        })?;
        Ok(())
    }

    /// Rebuild a view of the backups when the index is unreadable or missing.
    fn scan_orphan_backups(&self) -> Vec<HistoryEntry> {
        let Ok(read) = std::fs::read_dir(&self.directory) else {
            return Vec::new();
        };
        let mut entries = Vec::new();
        for entry in read.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(version) = name
                .strip_prefix('v')
                .and_then(|rest| rest.strip_suffix(".toml"))
                .and_then(|digits| digits.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(bytes) = std::fs::read(entry.path()) else {
                continue;
            };
            entries.push(HistoryEntry {
                version,
                created_unix: 0,
                origin: "unknown".into(),
                digest: hash_bytes(&bytes, Algorithm::Sha256),
                source_digest: None,
                bytes: bytes.len() as u64,
                note: String::new(),
            });
        }
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.version));
        entries
    }

    fn load_entry_settings(&self, entry: &HistoryEntry) -> Option<Settings> {
        let bytes = std::fs::read(self.backup_path(entry.version)).ok()?;
        if hash_bytes(&bytes, Algorithm::Sha256) != entry.digest {
            return None;
        }
        let text = std::str::from_utf8(&bytes).ok()?;
        Settings::from_toml(text).ok()
    }
}

impl LoadedSettings {
    fn with_problem(mut self, problem: String) -> Self {
        self.source = LoadSource::Unrecoverable { problem };
        self
    }
}

fn parse_valid(bytes: &[u8]) -> Option<Settings> {
    let text = std::str::from_utf8(bytes).ok()?;
    Settings::from_toml(text).ok()
}

/// Current Unix time in seconds, used as the history timestamp.
pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// SHA-256 digest of the settings file currently on disk, or `None` when it is absent.
pub fn file_digest(path: &Path) -> Option<String> {
    std::fs::read(path)
        .ok()
        .map(|bytes| hash_bytes(&bytes, Algorithm::Sha256))
}

/// Flatten a TOML value into dotted leaf keys. Arrays and scalars are leaves.
fn flatten_toml(prefix: &str, value: &toml::Value, out: &mut BTreeMap<String, toml::Value>) {
    match value {
        toml::Value::Table(table) => {
            for (key, child) in table {
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten_toml(&path, child, out);
            }
        }
        other => {
            out.insert(prefix.to_string(), other.clone());
        }
    }
}

fn flatten_settings(settings: &Settings) -> Result<BTreeMap<String, toml::Value>, HistoryError> {
    let text = settings
        .to_toml()
        .map_err(|error| HistoryError::Invalid(error.to_string()))?;
    let value: toml::Value =
        toml::from_str(&text).map_err(|error| HistoryError::Invalid(error.to_string()))?;
    let mut out = BTreeMap::new();
    flatten_toml("", &value, &mut out);
    Ok(out)
}

/// Dotted leaf keys whose value differs between two configurations.
pub fn diff_keys(backup: &Settings, current: &Settings) -> Vec<String> {
    let (Ok(left), Ok(right)) = (flatten_settings(backup), flatten_settings(current)) else {
        return Vec::new();
    };
    let mut keys: Vec<String> = left
        .keys()
        .chain(right.keys())
        .filter(|key| left.get(*key) != right.get(*key))
        .cloned()
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

/// Copy one dotted leaf key from `backup` into `target`.
pub fn apply_key(target: &mut Settings, backup: &Settings, key: &str) -> Result<(), HistoryError> {
    let backup_leaves = flatten_settings(backup)?;
    let value = backup_leaves
        .get(key)
        .ok_or_else(|| HistoryError::UnknownKey(key.to_string()))?;
    let mut current_text = target
        .to_toml()
        .map_err(|error| HistoryError::Invalid(error.to_string()))?;
    let mut current: toml::Value =
        toml::from_str(&current_text).map_err(|error| HistoryError::Invalid(error.to_string()))?;
    let segments: Vec<&str> = key.split('.').collect();
    let mut table = current
        .as_table_mut()
        .ok_or_else(|| HistoryError::Invalid("settings root is not a table".into()))?;
    for segment in &segments[..segments.len() - 1] {
        let entry = table
            .entry((*segment).to_string())
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
        table = entry
            .as_table_mut()
            .ok_or_else(|| HistoryError::UnknownKey(key.to_string()))?;
    }
    table.insert(segments.last().unwrap_or(&"").to_string(), value.clone());
    current_text = toml::to_string_pretty(&current)
        .map_err(|error| HistoryError::Invalid(error.to_string()))?;
    *target = Settings::from_toml(&current_text)
        .map_err(|error| HistoryError::Invalid(error.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> (tempfile::TempDir, SettingsHistory, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let history = SettingsHistory::in_profile(dir.path());
        (dir, history, path)
    }

    fn sha(bytes: &[u8]) -> String {
        hash_bytes(bytes, Algorithm::Sha256)
    }

    #[test]
    fn saves_record_bounded_versioned_backups_with_origin_and_digest() {
        let (_dir, history, path) = profile();
        let history = history.with_retention(2);
        let mut settings = Settings::default();
        assert_eq!(
            history
                .save(
                    &path,
                    &settings,
                    "cli.config.apply:appearance.theme",
                    100,
                    None
                )
                .unwrap()
                .backup_version,
            None
        );
        let mut digest = sha(&std::fs::read(&path).unwrap());
        for step in 0..4 {
            settings.language = format!("l{step}");
            let receipt = history
                .save(
                    &path,
                    &settings,
                    &format!("origin-{step}"),
                    101 + step as i64,
                    Some(&digest),
                )
                .unwrap();
            assert_eq!(receipt.backup_version, Some(step + 1));
            digest = receipt.digest;
            assert_eq!(sha(&std::fs::read(&path).unwrap()), digest);
        }
        let entries = history.entries();
        assert_eq!(entries.len(), 2, "retention keeps the two newest backups");
        assert_eq!(entries[0].version, 4);
        assert_eq!(entries[0].origin, "origin-3");
        assert_eq!(entries[1].version, 3);
        assert!(history.verify_entry(&entries[0]));
        assert!(!history.backup_path(1).exists());
        assert!(!history.backup_path(2).exists());
        let (restored, _) = history.load_version(4).unwrap();
        assert_eq!(restored.language, "l2");
        // The current file holds the latest settings.
        assert_eq!(Settings::load(&path).unwrap().language, "l3");
    }

    #[test]
    fn stale_baseline_is_refused_without_touching_file_or_history() {
        let (_dir, history, path) = profile();
        let settings = Settings::default();
        let first = history.save(&path, &settings, "seed", 1, None).unwrap();
        let before = std::fs::read(&path).unwrap();
        let mut changed = settings.clone();
        changed.language = "cs".into();
        let error = history
            .save(&path, &changed, "concurrent", 2, Some("wrong-baseline"))
            .unwrap_err();
        assert!(matches!(error, HistoryError::Stale { .. }), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(history.entries().is_empty());
        // The correct baseline succeeds.
        history
            .save(&path, &changed, "ok", 3, Some(&first.digest))
            .unwrap();
        assert_eq!(Settings::load(&path).unwrap().language, "cs");
    }

    #[test]
    fn corrupt_current_file_is_recovered_redacted_and_reported() {
        let (_dir, history, path) = profile();
        let settings = Settings {
            language: "cs".into(),
            ..Settings::default()
        };
        let first = history.save(&path, &settings, "seed", 1, None).unwrap();
        let mut newer = settings.clone();
        newer.language = "de".into();
        history
            .save(&path, &newer, "second", 2, Some(&first.digest))
            .unwrap();
        // Interrupted / damaged write: truncated TOML that still carries a legacy password line.
        std::fs::write(
            &path,
            "language = \"de\"\nftp = [ { host = \"x\"\npassword = \"legacy-secret\"\n",
        )
        .unwrap();
        let corrupt_digest = sha(&std::fs::read(&path).unwrap());
        // Saving over the corrupt file is refused, preserving the evidence.
        let error = history
            .save(
                &path,
                &Settings::default(),
                "would-destroy",
                3,
                Some(&corrupt_digest),
            )
            .unwrap_err();
        assert!(matches!(error, HistoryError::CorruptExisting(_)), "{error}");
        let loaded = history.load_or_recover(&path);
        match &loaded.source {
            LoadSource::Recovered {
                version,
                origin,
                corrupt_copy,
            } => {
                assert_eq!(*version, 1);
                assert_eq!(origin, "second");
                assert!(corrupt_copy.as_ref().is_some_and(|p| p.is_file()));
                let copy = std::fs::read_to_string(corrupt_copy.as_ref().unwrap()).unwrap();
                assert!(!copy.contains("legacy-secret"), "{copy}");
                assert!(copy.contains("[redacted]"));
            }
            other => panic!("expected recovery, got {other:?}"),
        }
        assert_eq!(loaded.settings.language, "cs");
        assert_eq!(Settings::load(&path).unwrap().language, "cs");
        assert_eq!(loaded.digest, Some(sha(&std::fs::read(&path).unwrap())));
    }

    #[test]
    fn unrecoverable_corruption_is_reported_and_file_is_left_alone() {
        let (_dir, history, path) = profile();
        std::fs::write(&path, "not = [valid").unwrap();
        let loaded = history.load_or_recover(&path);
        assert!(matches!(loaded.source, LoadSource::Unrecoverable { .. }));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not = [valid");
        assert_eq!(loaded.settings, Settings::default());
    }

    #[test]
    fn backups_never_contain_plaintext_credentials() {
        let (_dir, history, path) = profile();
        let mut settings = Settings::default();
        settings
            .ftp
            .connections
            .push(crate::config::SavedConnection {
                host: "example.com".into(),
                user: "bob".into(),
                password: "hunter2-plaintext".into(),
                ..Default::default()
            });
        let first = history.save(&path, &settings, "seed", 1, None).unwrap();
        settings.language = "cs".into();
        history
            .save(&path, &settings, "second", 2, Some(&first.digest))
            .unwrap();
        let backup = history.backup_path(1);
        let text = std::fs::read_to_string(&backup).unwrap();
        assert!(!text.contains("hunter2-plaintext"), "{text}");
        assert!(!text.contains("password"), "{text}");
    }

    #[test]
    fn previous_version_inspection_and_selective_rollback_restore_one_key() {
        let (_dir, history, path) = profile();
        let shared = Settings::default();
        let first = history.save(&path, &shared, "seed", 1, None).unwrap();
        let mut changed = shared.clone();
        changed.language = "cs".into();
        changed.display.font_size = 18.0;
        let second = history
            .save(&path, &changed, "second", 2, Some(&first.digest))
            .unwrap();
        let differ = history.changed_keys(1, &changed).unwrap();
        assert!(differ.contains(&"language".to_string()), "{differ:?}");
        assert!(
            differ.iter().any(|key| key.ends_with("font_size")),
            "{differ:?}"
        );
        history
            .restore_keys(&path, 1, &["language".to_string()], "owner", 3)
            .unwrap();
        let restored = Settings::load(&path).unwrap();
        assert_eq!(restored.language, "en");
        assert_eq!(restored.display.font_size, 18.0, "other key stays current");
        let unknown = history
            .restore_keys(&path, 1, &["does.not.exist".to_string()], "owner", 4)
            .unwrap_err();
        assert!(matches!(unknown, HistoryError::UnknownKey(_)), "{unknown}");
        // The selective rollback itself is recorded with a rollback origin.
        let latest = history.entries().into_iter().next().unwrap();
        assert_eq!(latest.origin, "rollback:owner");
        let _ = second;
    }

    #[test]
    fn full_rollback_reinstalls_the_old_configuration_and_keeps_current_in_history() {
        let (_dir, history, path) = profile();
        let original = Settings::default();
        let first = history.save(&path, &original, "seed", 1, None).unwrap();
        let mut changed = original.clone();
        changed.language = "cs".into();
        history
            .save(&path, &changed, "second", 2, Some(&first.digest))
            .unwrap();
        history.restore_version(&path, 1, "owner", 3).unwrap();
        assert_eq!(Settings::load(&path).unwrap(), original);
        let entries = history.entries();
        assert!(entries.iter().any(|entry| entry.origin == "rollback:owner"));
    }

    #[test]
    fn initialize_file_never_overwrites_existing_settings() {
        let (_dir, history, path) = profile();
        let settings = Settings::default();
        assert!(history.initialize_file(&path, &settings).unwrap());
        assert!(!history.initialize_file(&path, &settings).unwrap());
        assert!(!history.backup_path(1).exists());
    }
}
