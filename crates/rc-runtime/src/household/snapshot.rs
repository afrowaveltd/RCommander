//! Automatic and manual household snapshots.
//!
//! Snapshots are verified portable packages stored in the household's own `snapshots/` directory
//! (or the legacy profile snapshot directory). Retention keeps recent hourly points, daily and
//! weekly representatives, one verified pre-migration point and manual points separately. A new
//! snapshot is verified before any older recovery point is eligible for pruning, and the newest
//! verified recovery point is never deleted.

use super::package::{PackageVerification, export_package, verify_package};
use super::{
    HOUSEHOLD_SNAPSHOT_DIR, HouseholdError, HouseholdLocalConfig, HouseholdRuntime,
    atomic_write_json, legacy_snapshots_dir, read_json_existing, state_fingerprint,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const SNAPSHOT_INDEX_FILE: &str = "index.json";

#[cfg(test)]
thread_local! {
    static FAIL_NEXT_AUTOMATIC_SNAPSHOT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub fn test_only_fail_next_automatic_snapshot() {
    FAIL_NEXT_AUTOMATIC_SNAPSHOT.with(|slot| slot.set(true));
}

#[cfg(test)]
fn automatic_snapshot_failure_injected() -> bool {
    FAIL_NEXT_AUTOMATIC_SNAPSHOT.with(|slot| slot.replace(false))
}

#[cfg(not(test))]
fn automatic_snapshot_failure_injected() -> bool {
    false
}
const SNAPSHOT_INDEX_VERSION: u32 = 1;
const MIN_INTERVAL_SECONDS: i64 = 60;
const MAX_INTERVAL_SECONDS: i64 = 7 * 24 * 3600;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotKind {
    /// Routine automatic snapshot (recovery pool; retained by hourly/daily/weekly windows).
    #[default]
    Hourly,
    Daily,
    Weekly,
    PreMigration,
    Manual,
}

impl SnapshotKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Hourly => "hourly",
            Self::Daily => "daily",
            Self::Weekly => "weekly",
            Self::PreMigration => "pre_migration",
            Self::Manual => "manual",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "hourly" | "automatic" | "auto" => Some(Self::Hourly),
            "daily" => Some(Self::Daily),
            "weekly" => Some(Self::Weekly),
            "pre_migration" | "pre-migration" | "premigration" => Some(Self::PreMigration),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }

    fn is_automatic(self) -> bool {
        matches!(self, Self::Hourly | Self::Daily | Self::Weekly)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct SnapshotPolicy {
    pub enabled: bool,
    pub interval_seconds: i64,
    pub hourly_keep: usize,
    pub daily_keep: usize,
    pub weekly_keep: usize,
    pub pre_migration_keep: usize,
}

impl Default for SnapshotPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_seconds: 3600,
            hourly_keep: 2,
            daily_keep: 2,
            weekly_keep: 1,
            pre_migration_keep: 1,
        }
    }
}

impl SnapshotPolicy {
    pub fn validate(&self) -> Result<(), HouseholdError> {
        if !(MIN_INTERVAL_SECONDS..=MAX_INTERVAL_SECONDS).contains(&self.interval_seconds) {
            return Err(HouseholdError::new(
                "household_invalid_arguments",
                format!(
                    "Snapshot interval must be between {MIN_INTERVAL_SECONDS} and {MAX_INTERVAL_SECONDS} seconds."
                ),
            ));
        }
        if !(1..=48).contains(&self.hourly_keep)
            || !(1..=31).contains(&self.daily_keep)
            || !(1..=52).contains(&self.weekly_keep)
            || !(0..=16).contains(&self.pre_migration_keep)
        {
            return Err(HouseholdError::new(
                "household_invalid_arguments",
                "Snapshot retention counts are outside the bounded range.",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SnapshotEntry {
    pub file: String,
    pub kind: SnapshotKind,
    pub created_at: i64,
    pub size_bytes: u64,
    pub sha256: String,
    pub fingerprint: String,
    pub verified: bool,
    pub household_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct SnapshotIndex {
    version: u32,
    entries: Vec<SnapshotEntry>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SnapshotInfo {
    pub file: String,
    pub kind: String,
    pub created_at: i64,
    pub size_bytes: u64,
    pub verified: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct SnapshotStatus {
    pub enabled: bool,
    pub policy: SnapshotPolicy,
    pub healthy: bool,
    pub recovery_available: bool,
    pub last_verified_at: Option<i64>,
    pub last_snapshot_at: Option<i64>,
    pub age_seconds: Option<i64>,
    pub rpo_target_seconds: i64,
    pub warnings: Vec<String>,
    pub last_error: Option<String>,
    pub snapshots: Vec<SnapshotInfo>,
    pub total_bytes: u64,
    pub snapshots_dir: String,
}

fn index_path(snapshots_dir: &Path) -> PathBuf {
    snapshots_dir.join(SNAPSHOT_INDEX_FILE)
}

fn load_index(snapshots_dir: &Path) -> Result<SnapshotIndex, HouseholdError> {
    match read_json_existing::<SnapshotIndex>(&index_path(snapshots_dir))? {
        Some(index) => {
            if index.version > SNAPSHOT_INDEX_VERSION {
                return Err(HouseholdError::new(
                    "household_schema_unsupported",
                    "The snapshot index is newer than this build supports.",
                ));
            }
            Ok(index)
        }
        None => Ok(SnapshotIndex {
            version: SNAPSHOT_INDEX_VERSION,
            entries: Vec::new(),
        }),
    }
}

fn save_index(snapshots_dir: &Path, index: &SnapshotIndex) -> Result<(), HouseholdError> {
    std::fs::create_dir_all(snapshots_dir).map_err(|error| {
        HouseholdError::new(
            "household_io_error",
            format!("create snapshot directory: {error}"),
        )
    })?;
    atomic_write_json(&index_path(snapshots_dir), index)
}

fn snapshot_dir_for(runtime: &HouseholdRuntime, profile_dir: &Path) -> PathBuf {
    runtime.snapshots_dir(profile_dir)
}

/// Create and verify a new snapshot. The source household and older snapshots are never modified.
pub fn create_snapshot(
    runtime: &HouseholdRuntime,
    profile_dir: &Path,
    kind: SnapshotKind,
    now: i64,
) -> Result<SnapshotEntry, HouseholdError> {
    let snapshots_dir = snapshot_dir_for(runtime, profile_dir);
    std::fs::create_dir_all(&snapshots_dir).map_err(|error| {
        HouseholdError::new(
            "household_io_error",
            format!("create snapshot directory: {error}"),
        )
    })?;
    let mut index = load_index(&snapshots_dir)?;
    let fingerprint = state_fingerprint(runtime)?;
    if kind.is_automatic()
        && let Some(existing) = index
            .entries
            .iter()
            .filter(|entry| entry.verified && entry.fingerprint == fingerprint)
            .max_by_key(|entry| entry.created_at)
    {
        return Ok(existing.clone());
    }
    let file = format!(
        "snapshot-{}-{now}-{}.rchh",
        kind.code(),
        rc_core::random::random_hex(4)
    );
    let destination = snapshots_dir.join(&file);
    let verification = export_package(runtime, &destination, Some(kind.code()), now)?;
    let entry = SnapshotEntry {
        file,
        kind,
        created_at: now,
        size_bytes: verification.package_bytes,
        sha256: verification.package_sha256.clone(),
        fingerprint,
        verified: true,
        household_id: runtime.household_id.clone(),
    };
    index.entries.push(entry.clone());
    save_index(&snapshots_dir, &index)?;
    let mut local = HouseholdLocalConfig::load(profile_dir)?;
    let policy = local.snapshots.clone();
    if prune_retention(&snapshots_dir, &mut index, &policy) {
        save_index(&snapshots_dir, &index)?;
    }
    local.last_snapshot_at = Some(now);
    local.last_verified_snapshot_at = Some(now);
    local.last_snapshot_fingerprint = Some(entry.fingerprint.clone());
    local.last_snapshot_error = None;
    local.save(profile_dir)?;
    let _ = verification;
    Ok(entry)
}

/// Apply retention to the in-memory index and delete only snapshots made obsolete by a newly
/// verified point. Returns true when entries changed.
fn prune_retention(
    snapshots_dir: &Path,
    index: &mut SnapshotIndex,
    policy: &SnapshotPolicy,
) -> bool {
    if index.entries.is_empty() {
        return false;
    }
    let newest_verified = index
        .entries
        .iter()
        .filter(|entry| entry.verified)
        .max_by_key(|entry| entry.created_at)
        .map(|entry| entry.file.clone());
    let mut keep: std::collections::BTreeSet<String> = newest_verified.into_iter().collect();
    for entry in index.entries.iter() {
        if entry.kind == SnapshotKind::Manual {
            keep.insert(entry.file.clone());
        }
    }
    let mut pre_migration: Vec<&SnapshotEntry> = index
        .entries
        .iter()
        .filter(|entry| entry.kind == SnapshotKind::PreMigration)
        .collect();
    pre_migration.sort_by_key(|entry| std::cmp::Reverse(entry.created_at));
    for entry in pre_migration.into_iter().take(policy.pre_migration_keep) {
        keep.insert(entry.file.clone());
    }
    let mut automatic: Vec<&SnapshotEntry> = index
        .entries
        .iter()
        .filter(|entry| entry.kind.is_automatic())
        .collect();
    automatic.sort_by_key(|entry| std::cmp::Reverse(entry.created_at));
    for entry in automatic.iter().take(policy.hourly_keep) {
        keep.insert(entry.file.clone());
    }
    let mut days: std::collections::BTreeMap<i64, &SnapshotEntry> =
        std::collections::BTreeMap::new();
    for entry in automatic.iter() {
        days.entry(entry.created_at.div_euclid(86_400))
            .or_insert(entry);
    }
    for (_, entry) in days.into_iter().rev().take(policy.daily_keep) {
        keep.insert(entry.file.clone());
    }
    let mut weeks: std::collections::BTreeMap<i64, &SnapshotEntry> =
        std::collections::BTreeMap::new();
    for entry in automatic.iter() {
        weeks
            .entry(entry.created_at.div_euclid(604_800))
            .or_insert(entry);
    }
    for (_, entry) in weeks.into_iter().rev().take(policy.weekly_keep) {
        keep.insert(entry.file.clone());
    }
    let mut changed = false;
    let mut retained = Vec::new();
    for entry in std::mem::take(&mut index.entries) {
        if keep.contains(&entry.file) {
            retained.push(entry);
            continue;
        }
        let path = snapshots_dir.join(&entry.file);
        match std::fs::remove_file(&path) {
            Ok(()) => changed = true,
            Err(_) if !path.exists() => changed = true,
            Err(_) => retained.push(entry),
        }
    }
    index.entries = retained;
    changed
}

/// Public status: health, timestamps, integrity availability, storage usage and warnings.
pub fn snapshot_status(
    runtime: &HouseholdRuntime,
    profile_dir: &Path,
    config: &HouseholdLocalConfig,
    now: i64,
) -> Result<SnapshotStatus, HouseholdError> {
    let snapshots_dir = snapshot_dir_for(runtime, profile_dir);
    let index_result = load_index(&snapshots_dir);
    let mut warnings = Vec::new();
    let mut entries = match index_result {
        Ok(index) => index.entries,
        Err(error) => {
            warnings.push(format!(
                "snapshot index is unreadable ({}); individual snapshot files were not pruned",
                error.code()
            ));
            Vec::new()
        }
    };
    let mut indexed: std::collections::BTreeSet<String> =
        entries.iter().map(|entry| entry.file.clone()).collect();
    if let Ok(read) = std::fs::read_dir(&snapshots_dir) {
        for entry in read.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.ends_with(".rchh") || indexed.contains(&name) {
                continue;
            }
            indexed.insert(name.clone());
            let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
            let parsed_kind = name
                .strip_prefix("snapshot-")
                .and_then(|rest| rest.split('-').next())
                .and_then(SnapshotKind::parse)
                .unwrap_or(SnapshotKind::Manual);
            warnings.push(format!(
                    "snapshot `{name}` is not in the verified index; run `rcommander household verify` on it"
                ));
            entries.push(SnapshotEntry {
                file: name,
                kind: parsed_kind,
                created_at: entry
                    .metadata()
                    .ok()
                    .and_then(|meta| meta.modified().ok())
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|duration| duration.as_secs() as i64)
                    .unwrap_or(0),
                size_bytes: size,
                sha256: String::new(),
                fingerprint: String::new(),
                verified: false,
                household_id: runtime.household_id.clone(),
            });
        }
    }
    let latest_fingerprint = entries
        .iter()
        .filter(|entry| {
            entry.verified
                && !entry.fingerprint.is_empty()
                && snapshots_dir.join(&entry.file).is_file()
        })
        .max_by_key(|entry| entry.created_at)
        .map(|entry| entry.fingerprint.clone());
    let mut infos = Vec::new();
    let mut total_bytes = 0u64;
    let mut last_verified_at = None;
    let mut last_snapshot_at = None;
    for entry in entries {
        let path = snapshots_dir.join(&entry.file);
        let metadata = std::fs::metadata(&path).ok();
        if metadata.is_none() && entry.verified {
            warnings.push(format!(
                "verified snapshot `{}` is missing from the snapshot directory",
                entry.file
            ));
        }
        if let Some(metadata) = &metadata {
            total_bytes = total_bytes.saturating_add(metadata.len());
        }
        let exists = metadata.is_some();
        if exists {
            last_snapshot_at = Some(
                last_snapshot_at.map_or(entry.created_at, |value: i64| value.max(entry.created_at)),
            );
        }
        if entry.verified && exists {
            last_verified_at = Some(
                last_verified_at.map_or(entry.created_at, |value: i64| value.max(entry.created_at)),
            );
        }
        infos.push(SnapshotInfo {
            file: entry.file,
            kind: entry.kind.code().to_string(),
            created_at: entry.created_at,
            size_bytes: metadata.map(|meta| meta.len()).unwrap_or(entry.size_bytes),
            verified: entry.verified && exists,
        });
    }
    infos.sort_by_key(|entry| std::cmp::Reverse(entry.created_at));
    let recovery_available = last_verified_at.is_some();
    if !config.snapshots.enabled {
        warnings.push("automatic household snapshots are disabled".to_string());
    } else if !recovery_available {
        warnings.push(
            "no verified household snapshot is available yet; create one before moving or reinstalling"
                .to_string(),
        );
    } else if let Ok(fingerprint) = state_fingerprint(runtime) {
        let last_fingerprint = config
            .last_snapshot_fingerprint
            .as_deref()
            .or(latest_fingerprint.as_deref());
        if last_fingerprint != Some(fingerprint.as_str()) {
            let since = last_snapshot_at.unwrap_or(0);
            if now.saturating_sub(since) >= config.snapshots.interval_seconds {
                warnings.push(format!(
                    "household state changed and the recovery objective (~{} min) is not met; an automatic snapshot is due",
                    (config.snapshots.interval_seconds / 60).max(1)
                ));
            }
        }
    }
    if let Some(error) = &config.last_snapshot_error {
        warnings.push(format!("last automatic snapshot failed: {error}"));
    }
    let age_seconds = last_verified_at.map(|at| now.saturating_sub(at).max(0));
    Ok(SnapshotStatus {
        enabled: config.snapshots.enabled,
        policy: config.snapshots.clone(),
        healthy: recovery_available && config.last_snapshot_error.is_none(),
        recovery_available,
        last_verified_at,
        last_snapshot_at,
        age_seconds,
        rpo_target_seconds: config.snapshots.interval_seconds,
        warnings,
        last_error: config.last_snapshot_error.clone(),
        snapshots: infos,
        total_bytes,
        snapshots_dir: snapshots_dir.to_string_lossy().to_string(),
    })
}

/// Automatic tick: creates a snapshot only when persistent state changed and the configured
/// interval elapsed. A failed attempt records an error and never removes older verified points.
pub fn automatic_tick(
    runtime: &HouseholdRuntime,
    profile_dir: &Path,
    now: i64,
) -> Result<SnapshotStatus, HouseholdError> {
    let mut config = HouseholdLocalConfig::load(profile_dir)?;
    if config.snapshots.enabled {
        let snapshots_dir = snapshot_dir_for(runtime, profile_dir);
        let index = load_index(&snapshots_dir).unwrap_or(SnapshotIndex {
            version: SNAPSHOT_INDEX_VERSION,
            entries: Vec::new(),
        });
        let latest_fingerprint = index
            .entries
            .iter()
            .filter(|entry| entry.verified)
            .max_by_key(|entry| entry.created_at)
            .map(|entry| entry.fingerprint.clone());
        match state_fingerprint(runtime) {
            Ok(fingerprint) => {
                let unchanged = config
                    .last_snapshot_fingerprint
                    .as_deref()
                    .is_some_and(|stored| stored == fingerprint)
                    || latest_fingerprint.as_deref() == Some(fingerprint.as_str());
                if unchanged {
                    // Nothing to preserve; keep healthy state without creating duplicate files.
                } else {
                    let due = config.last_snapshot_at.is_none_or(|at| {
                        now.saturating_sub(at) >= config.snapshots.interval_seconds
                    });
                    if due {
                        let outcome = if automatic_snapshot_failure_injected() {
                            Err(HouseholdError::new(
                                "household_snapshot_failed",
                                "simulated snapshot failure for recovery testing",
                            ))
                        } else {
                            create_snapshot(runtime, profile_dir, SnapshotKind::Hourly, now)
                        };
                        match outcome {
                            Ok(entry) => {
                                config.last_snapshot_at = Some(entry.created_at);
                                config.last_verified_snapshot_at = Some(entry.created_at);
                                config.last_snapshot_fingerprint = Some(entry.fingerprint);
                                config.last_snapshot_error = None;
                            }
                            Err(error) => {
                                config.last_snapshot_error =
                                    Some(format!("{}: {}", error.code(), error.message()));
                            }
                        }
                        config.save(profile_dir)?;
                    }
                }
            }
            Err(error) => {
                config.last_snapshot_error = Some(format!("{}: {}", error.code(), error.message()));
                config.save(profile_dir)?;
            }
        }
    }
    snapshot_status(runtime, profile_dir, &config, now)
}

/// Update snapshot policy (validated) and save host-local configuration.
pub fn update_policy(
    profile_dir: &Path,
    policy: SnapshotPolicy,
) -> Result<SnapshotPolicy, HouseholdError> {
    policy.validate()?;
    let mut config = HouseholdLocalConfig::load(profile_dir)?;
    config.snapshots = policy.clone();
    config.save(profile_dir)?;
    Ok(policy)
}

/// Verify one snapshot file in a snapshots directory (explicit user action).
pub fn verify_snapshot(
    snapshots_dir: &Path,
    file: &str,
) -> Result<PackageVerification, HouseholdError> {
    if file.contains('/') || file.contains('\\') || file.contains("..") || !file.ends_with(".rchh")
    {
        return Err(HouseholdError::new(
            "household_unsafe_path",
            "Snapshot file name is not a plain `.rchh` file.",
        ));
    }
    verify_package(&snapshots_dir.join(file))
}

/// Test helper: expose retention pruning over a synthetic index.
#[doc(hidden)]
pub fn test_only_prune(
    snapshots_dir: &Path,
    entries: &mut Vec<SnapshotEntry>,
    policy: &SnapshotPolicy,
) -> bool {
    let mut index = SnapshotIndex {
        version: SNAPSHOT_INDEX_VERSION,
        entries: std::mem::take(entries),
    };
    let changed = prune_retention(snapshots_dir, &mut index, policy);
    *entries = index.entries;
    changed
}

/// Test helper: legacy snapshots directory path.
pub fn test_only_legacy_dir(profile_dir: &Path) -> PathBuf {
    legacy_snapshots_dir(profile_dir)
}

/// Test helper: constant filename for snapshot index.
pub fn test_only_snapshot_dir_name() -> &'static str {
    HOUSEHOLD_SNAPSHOT_DIR
}
