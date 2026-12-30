//! Household preservation, recovery and portability (Milestone 2E.11).
//!
//! The **House** is the host installation: RCommander build, hardware, local models, settings,
//! credentials and machine permissions. The **Household** is the portable community of residents:
//! stable identities, rooms, personal belongings, correspondence, SOUL profiles and their durable
//! state. A household has its own `hh:` identity and can live either profile-locally (legacy
//! default, compatible with 2E.9/2E.10 data) or in a configurable portable directory that both a
//! Windows and a Linux installation can open from shared storage.
//!
//! All portable operations use a versioned ZIP package (`rcommander-household-package`), verified
//! before activation, staged next to the destination, and activated by an atomic directory rename
//! where the filesystem supports it. Workplace tasks/evidence, external sessions, consultations,
//! host settings, credentials, API keys, tokens and machine permissions are deliberately not part
//! of a household package.

pub mod lease;
pub mod package;
pub mod snapshot;

pub use lease::{HouseholdLease, LeaseStatus};
pub use snapshot::{SnapshotEntry, SnapshotInfo, SnapshotKind, SnapshotPolicy, SnapshotStatus};

use crate::durable_tasks::SqliteTaskStore;
use crate::external_sessions::ExternalSessionService;
use crate::mailbox::MailboxService;
use crate::residence::ResidenceService;
use crate::session_store::{SESSION_SCHEMA_VERSION, StorageError, profile_identity};
use rc_core::checksum::{Algorithm, hash_bytes};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const HOUSEHOLD_FORMAT_VERSION: u32 = 1;
pub const HOUSEHOLD_PACKAGE_FORMAT: &str = "rcommander-household-package";
pub const HOUSEHOLD_PACKAGE_VERSION: u32 = 2;
pub const HOUSEHOLD_MANIFEST_FILE: &str = "household.json";
pub const LEGACY_MANIFEST_FILE: &str = "household-manifest.json";
pub const HOUSEHOLD_DATABASE_FILE: &str = "household.sqlite3";
pub const HOUSEHOLD_LOCAL_CONFIG_FILE: &str = "household_local.json";
pub const RESTORE_MARKER_FILE: &str = "household_restore_pending.json";
pub const HOUSEHOLD_RESIDENCE_DIR: &str = "token-house";
pub const HOUSEHOLD_SOUL_FILE: &str = "agent_souls.json";
pub const HOUSEHOLD_SNAPSHOT_DIR: &str = "snapshots";
pub const LEGACY_SNAPSHOT_DIR: &str = "household-snapshots";

/// Household-owned tables in the shared schema. Everything else in the profile session database
/// (workplace tasks/evidence, external sessions, consultations, proposals, continuation records)
/// belongs to the House/workplace and is neither exported nor restored.
pub const HOUSEHOLD_TABLES: &[&str] = &[
    "residents",
    "resident_rooms",
    "residence_audit",
    "mailbox_identities",
    "mailbox_aliases",
    "mailbox_messages",
    "mailbox_recipients",
    "mailbox_items",
    "mailbox_drafts",
    "mailbox_preferences",
    "mailbox_idempotency",
    "memory_entries",
    "memory_versions",
    "memory_offers",
    "memory_albums",
    "memory_links",
    "memory_shares",
    "memory_tombstones",
];

/// Precise, secret-free inventory shown in package manifests, previews and status.
pub const HOUSEHOLD_EXCLUDED: &[&str] = &[
    "host settings and UI preferences",
    "host installed models, providers and credentials (API keys, wallet, tokens)",
    "host machine-specific permissions and external-session grants",
    "workplace tasks, task evidence, proposals, continuation records and consultations",
    "local snapshots and temporary staging/lock files",
    "plugins, browser profiles, caches and unrelated profile files",
];

pub const HOUSEHOLD_UNSUPPORTED: &[&str] = &[
    "non-personal memory scopes, PostgreSQL/shared memory adapters, future federated knowledge sources (designed in AM.5, not implemented), and shared workplace order workspaces (ORD.1, stored separately under the profile orders directory and excluded from residential household packages)",
    "external network/mail transport and federation state",
];

/// Stable categorized household error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdError {
    code: &'static str,
    message: String,
}

impl HouseholdError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn code(&self) -> &'static str {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for HouseholdError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for HouseholdError {}

impl From<StorageError> for HouseholdError {
    fn from(error: StorageError) -> Self {
        let code = match error {
            StorageError::Corrupt(_) => "household_corrupt",
            StorageError::UnsupportedSchema { .. } => "household_schema_unsupported",
            StorageError::ProfileMismatch(_) => "household_identity_conflict",
            StorageError::Locked(_) => "household_locked",
            StorageError::DiskFull(_) => "household_insufficient_space",
            StorageError::Unavailable(_) => "household_unavailable",
            StorageError::ReadOnly(_) => "household_storage_read_only",
            _ => "household_io_error",
        };
        Self::new(code, error.detail())
    }
}

fn map_io(context: &str, error: std::io::Error) -> HouseholdError {
    let code = match error.kind() {
        std::io::ErrorKind::PermissionDenied => "household_storage_read_only",
        std::io::ErrorKind::NotFound => "household_unavailable",
        _ => "household_io_error",
    };
    HouseholdError::new(code, format!("{context}: {error}"))
}

pub(crate) fn read_json_existing<T: serde::de::DeserializeOwned>(
    path: &Path,
) -> Result<Option<T>, HouseholdError> {
    let Some(bytes) = rc_core::atomic_file::read_existing(path)
        .map_err(|error| map_io("read household file", error))?
    else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes).map(Some).map_err(|_| {
        HouseholdError::new(
            "household_corrupt",
            "A household metadata file is invalid; existing data was preserved.",
        )
    })
}

pub(crate) fn atomic_write_json<T: serde::Serialize>(
    path: &Path,
    value: &T,
) -> Result<(), HouseholdError> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| {
        HouseholdError::new(
            "household_corrupt",
            "Household metadata serialization failed.",
        )
    })?;
    rc_core::atomic_file::write_validated_atomic(path, &bytes, |written| {
        serde_json::from_slice::<serde_json::Value>(written)
            .map(|_| ())
            .map_err(|_| "household JSON did not validate".to_string())
    })
    .map_err(|error| {
        HouseholdError::new(
            "household_io_error",
            format!("could not publish household metadata: {error}"),
        )
    })
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HouseholdManifest {
    pub format_version: u32,
    pub household_id: String,
    pub display_name: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub record_revision: u64,
    pub record_digest: String,
}

impl HouseholdManifest {
    pub fn new(household_id: impl Into<String>, display_name: &str, now: i64) -> Self {
        let mut manifest = Self {
            format_version: HOUSEHOLD_FORMAT_VERSION,
            household_id: household_id.into(),
            display_name: normalize_display_name(display_name),
            created_at: now,
            updated_at: now,
            record_revision: 1,
            record_digest: String::new(),
        };
        manifest.seal();
        manifest
    }

    pub fn seal(&mut self) {
        self.record_digest = crate::durable_tasks::compute_digest(self);
    }

    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty()
            && self.record_digest == crate::durable_tasks::compute_digest(self)
    }

    pub fn validate(&self) -> Result<(), HouseholdError> {
        if self.format_version > HOUSEHOLD_FORMAT_VERSION {
            return Err(HouseholdError::new(
                "household_schema_unsupported",
                "This household was written by a newer RCommander household format.",
            ));
        }
        validate_household_id(&self.household_id)?;
        if !self.verify_digest() {
            return Err(HouseholdError::new(
                "household_corrupt",
                "Household manifest integrity verification failed; data was preserved.",
            ));
        }
        Ok(())
    }
}

fn normalize_display_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        "Household".to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
}

pub fn validate_household_id(value: &str) -> Result<(), HouseholdError> {
    let Some(rest) = value.strip_prefix("hh:") else {
        return Err(HouseholdError::new(
            "household_invalid_manifest",
            "Household identity must use the `hh:<24 hex>` form.",
        ));
    };
    if rest.len() != 24 || !rest.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(HouseholdError::new(
            "household_invalid_manifest",
            "Household identity must use the `hh:<24 hex>` form.",
        ));
    }
    Ok(())
}

pub fn new_household_id() -> String {
    format!("hh:{}", rc_core::random::random_hex(12))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct HouseholdLocalConfig {
    pub version: u32,
    /// Host-local path to the portable household directory. `None` keeps the legacy
    /// profile-local household (compatible with 2E.9/2E.10 data).
    pub storage_path: Option<String>,
    pub snapshots: SnapshotPolicy,
    pub last_snapshot_at: Option<i64>,
    pub last_snapshot_fingerprint: Option<String>,
    pub last_snapshot_error: Option<String>,
    pub last_verified_snapshot_at: Option<i64>,
}

impl Default for HouseholdLocalConfig {
    fn default() -> Self {
        Self {
            version: 1,
            storage_path: None,
            snapshots: SnapshotPolicy::default(),
            last_snapshot_at: None,
            last_snapshot_fingerprint: None,
            last_snapshot_error: None,
            last_verified_snapshot_at: None,
        }
    }
}

impl HouseholdLocalConfig {
    pub fn load(profile_dir: &Path) -> Result<Self, HouseholdError> {
        let path = local_config_path(profile_dir);
        let Some(config) = read_json_existing::<Self>(&path)? else {
            return Ok(Self::default());
        };
        if config.version > 1 {
            return Err(HouseholdError::new(
                "household_schema_unsupported",
                "The host household configuration is newer than this build supports.",
            ));
        }
        Ok(config)
    }

    pub fn save(&self, profile_dir: &Path) -> Result<(), HouseholdError> {
        std::fs::create_dir_all(profile_dir)
            .map_err(|error| map_io("create profile directory", error))?;
        atomic_write_json(&local_config_path(profile_dir), self)
    }

    fn reset_snapshot_state(&mut self) {
        self.last_snapshot_at = None;
        self.last_snapshot_fingerprint = None;
        self.last_snapshot_error = None;
        self.last_verified_snapshot_at = None;
    }
}

pub fn local_config_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join(HOUSEHOLD_LOCAL_CONFIG_FILE)
}

pub fn legacy_manifest_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join(LEGACY_MANIFEST_FILE)
}

pub fn legacy_snapshots_dir(profile_dir: &Path) -> PathBuf {
    profile_dir.join(LEGACY_SNAPSHOT_DIR)
}

pub fn restore_marker_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join(RESTORE_MARKER_FILE)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RestoreMarker {
    pub package_digest: String,
    pub household_id: String,
    pub target_storage: PathBuf,
    pub stage_path: PathBuf,
    pub phase: String,
    pub created_at: i64,
}

/// Resolved household-owned data context for services. `lease` is held for the lifetime of the
/// context when the household lives in a portable directory.
#[derive(Clone)]
pub struct HouseholdRuntime {
    pub household_id: String,
    /// Binding written into household records and verified on load. For portable storage this is
    /// the stable household id; for legacy profile-local storage it is the profile identity, so
    /// existing 2E.9/2E.10 records remain valid unchanged.
    pub profile_id: String,
    pub data_root: PathBuf,
    pub store: SqliteTaskStore,
    pub storage_path: Option<PathBuf>,
    pub manifest: HouseholdManifest,
    _lease: Option<Arc<HouseholdLease>>,
}

impl std::fmt::Debug for HouseholdRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HouseholdRuntime")
            .field("household_id", &self.household_id)
            .field("profile_id", &self.profile_id)
            .field("data_root", &self.data_root)
            .field("storage_path", &self.storage_path)
            .finish()
    }
}

impl HouseholdRuntime {
    pub fn is_portable(&self) -> bool {
        self.storage_path.is_some()
    }

    /// Check that this runtime still owns a valid, clean lease participant. Legacy profile-local
    /// households have no portable lease and always return true.
    pub fn lease_is_current(&self) -> bool {
        match &self._lease {
            Some(lease) => lease.is_current(),
            None => true,
        }
    }

    pub fn snapshots_dir(&self, profile_dir: &Path) -> PathBuf {
        match &self.storage_path {
            Some(root) => root.join(HOUSEHOLD_SNAPSHOT_DIR),
            None => legacy_snapshots_dir(profile_dir),
        }
    }

    /// Resolve the active household for a host profile. Legacy profile-local data keeps working
    /// unchanged; a configured portable location that is missing or corrupt fails closed and
    /// never silently creates a replacement household.
    pub fn resolve(
        profile_dir: &Path,
        host_store: SqliteTaskStore,
        recover_unclean: bool,
    ) -> Result<Self, HouseholdError> {
        let config = HouseholdLocalConfig::load(profile_dir)?;
        if let Some(path) = config.storage_path.as_deref() {
            let root = PathBuf::from(path);
            return Self::open_portable(&root, recover_unclean, now_unix());
        }
        Self::resolve_legacy(profile_dir, host_store, now_unix())
    }

    pub fn resolve_legacy(
        profile_dir: &Path,
        host_store: SqliteTaskStore,
        now: i64,
    ) -> Result<Self, HouseholdError> {
        std::fs::create_dir_all(profile_dir)
            .map_err(|error| map_io("create profile directory", error))?;
        let manifest_path = legacy_manifest_path(profile_dir);
        let manifest = match read_json_existing::<HouseholdManifest>(&manifest_path)? {
            Some(manifest) => {
                manifest.validate()?;
                manifest
            }
            None => {
                let manifest = HouseholdManifest::new(new_household_id(), "Household", now);
                atomic_write_json(&manifest_path, &manifest)?;
                manifest
            }
        };
        let profile_id = profile_identity(profile_dir);
        Ok(Self {
            household_id: manifest.household_id.clone(),
            profile_id,
            data_root: profile_dir.to_path_buf(),
            store: host_store,
            storage_path: None,
            manifest,
            _lease: None,
        })
    }

    pub fn open_portable(
        root: &Path,
        recover_unclean: bool,
        now: i64,
    ) -> Result<Self, HouseholdError> {
        if !root.exists() {
            return Err(HouseholdError::new(
                "household_unavailable",
                "The configured household storage location is unavailable. Existing household data was not touched and no replacement household was created.",
            ));
        }
        if !root.is_dir() {
            return Err(HouseholdError::new(
                "household_unavailable",
                "The configured household storage location is not a directory.",
            ));
        }
        let manifest = read_manifest(root)?;
        let lease = HouseholdLease::acquire(root, &manifest.household_id, now, recover_unclean)?;
        let database = root.join(HOUSEHOLD_DATABASE_FILE);
        if !database.is_file() {
            return Err(HouseholdError::new(
                "household_corrupt",
                "The household database is missing from the storage location; existing data was preserved.",
            ));
        }
        let store = SqliteTaskStore::open_for_profile(&database, &manifest.household_id)
            .map_err(HouseholdError::from)?;
        verify_quick_check(&store)?;
        Ok(Self {
            household_id: manifest.household_id.clone(),
            profile_id: manifest.household_id.clone(),
            data_root: root.to_path_buf(),
            store,
            storage_path: Some(root.to_path_buf()),
            manifest,
            _lease: Some(lease),
        })
    }

    pub fn soul_path(&self) -> PathBuf {
        self.data_root.join(HOUSEHOLD_SOUL_FILE)
    }

    pub fn personal_root(&self) -> PathBuf {
        self.data_root.join(HOUSEHOLD_RESIDENCE_DIR)
    }

    /// Mailbox service over this household's data store while external-session authentication
    /// stays on the host profile store.
    pub fn mailbox_service(&self, external: &ExternalSessionService) -> MailboxService {
        MailboxService::with_storage(
            self.store.clone(),
            external.clone(),
            self.profile_id.clone(),
        )
    }

    /// Residence service over this household's data store/root. One service per process gives
    /// transient window disclosures a stable boot identity.
    pub fn residence_service(&self, external: &ExternalSessionService) -> ResidenceService {
        ResidenceService::with_storage_boot_id(
            self.store.clone(),
            external.clone(),
            self.data_root.clone(),
            self.profile_id.clone(),
            format!("boot-{}", rc_core::random::random_hex(12)),
        )
    }

    pub fn residence_service_with_boot(
        &self,
        external: &ExternalSessionService,
        boot_id: impl Into<String>,
    ) -> ResidenceService {
        ResidenceService::with_storage_boot_id(
            self.store.clone(),
            external.clone(),
            self.data_root.clone(),
            self.profile_id.clone(),
            boot_id,
        )
    }
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

pub fn read_manifest(root: &Path) -> Result<HouseholdManifest, HouseholdError> {
    let path = root.join(HOUSEHOLD_MANIFEST_FILE);
    let manifest = read_json_existing::<HouseholdManifest>(&path)?.ok_or_else(|| {
        HouseholdError::new(
            "household_not_initialized",
            "No household manifest was found at this location.",
        )
    })?;
    manifest.validate()?;
    Ok(manifest)
}

pub(crate) fn verify_quick_check(store: &SqliteTaskStore) -> Result<(), HouseholdError> {
    let result: String = store
        .database()
        .read(|connection| {
            connection
                .query_row("PRAGMA quick_check", [], |row| row.get(0))
                .map_err(crate::session_store::map_sql_error)
        })
        .map_err(HouseholdError::from)?;
    if result != "ok" {
        return Err(HouseholdError::new(
            "household_corrupt",
            "SQLite quick integrity check failed; existing data was preserved for recovery.",
        ));
    }
    Ok(())
}

/// Verify manifest digest, SQLite integrity and every household record's identity and digest.
pub fn verify_household_integrity(runtime: &HouseholdRuntime) -> Result<(), HouseholdError> {
    runtime.manifest.validate()?;
    verify_quick_check(&runtime.store)?;
    runtime
        .store
        .database()
        .read(|connection| {
            package::verify_household_tables(connection, &runtime.profile_id).map_err(|error| {
                crate::session_store::StorageError::Corrupt(error.message().to_string())
            })
        })
        .map_err(HouseholdError::from)?;
    Ok(())
}

/// Table row counts for household-owned tables (work tables are never counted or exported).
pub fn household_table_counts(
    store: &SqliteTaskStore,
) -> Result<BTreeMap<String, u64>, HouseholdError> {
    store
        .database()
        .read(|connection| {
            let mut counts = BTreeMap::new();
            for table in HOUSEHOLD_TABLES {
                let count: i64 = connection
                    .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                        row.get(0)
                    })
                    .map_err(crate::session_store::map_sql_error)?;
                counts.insert((*table).to_string(), count.max(0) as u64);
            }
            Ok(counts)
        })
        .map_err(HouseholdError::from)
}

/// True when a profile already contains legacy household-owned data (2E.9/2E.10 or SOUL).
pub fn profile_has_household_data(
    profile_dir: &Path,
    host_store: &SqliteTaskStore,
) -> Result<bool, HouseholdError> {
    let counts = household_table_counts(host_store)?;
    if counts.values().any(|count| *count > 0) {
        return Ok(true);
    }
    if profile_dir.join(HOUSEHOLD_SOUL_FILE).is_file() {
        return Ok(true);
    }
    let residence = profile_dir.join(HOUSEHOLD_RESIDENCE_DIR);
    if residence.is_dir() {
        let mut entries = std::fs::read_dir(&residence)
            .map_err(|error| map_io("inspect residence directory", error))?;
        if entries.next().is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// True when a directory contains any entry (used to refuse accidental initialization).
fn directory_non_empty(path: &Path) -> Result<bool, HouseholdError> {
    let mut entries =
        std::fs::read_dir(path).map_err(|error| map_io("inspect directory", error))?;
    Ok(entries.next().is_some())
}

fn staging_sibling(target: &Path, label: &str) -> Result<PathBuf, HouseholdError> {
    let parent = target
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|error| map_io("create household parent directory", error))?;
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "household".to_string());
    Ok(parent.join(format!(
        ".{name}.{label}-{}",
        rc_core::random::random_hex(6)
    )))
}

fn sync_dir(path: &Path) {
    #[cfg(unix)]
    {
        if let Ok(directory) = std::fs::File::open(path) {
            let _ = directory.sync_all();
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

/// Create a brand-new portable household directory with an empty database and manifest. Refuses
/// non-empty existing paths and never overwrites anything.
pub fn create_portable_household(
    target: &Path,
    display_name: &str,
    now: i64,
) -> Result<HouseholdManifest, HouseholdError> {
    if target.exists() {
        if !target.is_dir() {
            return Err(HouseholdError::new(
                "household_initialization_refused",
                "The chosen household storage path exists and is not a directory; existing data was not touched.",
            ));
        }
        if directory_non_empty(target)? {
            return Err(HouseholdError::new(
                "household_initialization_refused",
                "The chosen household storage directory is not empty; refusing to initialize over existing data.",
            ));
        }
    }
    let staging = staging_sibling(target, "init")?;
    std::fs::create_dir_all(&staging).map_err(|error| map_io("create staging household", error))?;
    let manifest = HouseholdManifest::new(new_household_id(), display_name, now);
    let result = (|| -> Result<HouseholdManifest, HouseholdError> {
        let database = staging.join(HOUSEHOLD_DATABASE_FILE);
        let _store = SqliteTaskStore::open_for_profile(&database, &manifest.household_id)
            .map_err(HouseholdError::from)?;
        drop(_store);
        atomic_write_json(&staging.join(HOUSEHOLD_MANIFEST_FILE), &manifest)?;
        if target.exists() {
            // Empty directory already exists: move contents in with rename of the directory when
            // possible; otherwise rename each top-level entry atomically.
            if directory_non_empty(target)? {
                return Err(HouseholdError::new(
                    "household_initialization_refused",
                    "The household storage directory became non-empty during initialization; existing data was preserved.",
                ));
            }
            std::fs::remove_dir(target)
                .map_err(|error| map_io("prepare household directory", error))?;
        }
        std::fs::rename(&staging, target)
            .map_err(|error| map_io("activate household directory", error))?;
        sync_dir(target.parent().unwrap_or_else(|| Path::new(".")));
        Ok(manifest)
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

pub struct ConfigureStorageOptions {
    pub adopt_profile: bool,
    pub confirm: bool,
    pub recover_unclean: bool,
    pub now: i64,
}

/// Point this host profile at a portable household storage directory. Existing household
/// directories open only when no legacy profile data would be silently abandoned; new directories
/// are created only when empty (or from the profile's own household data with `adopt_profile`).
/// The original profile data is never deleted.
pub fn configure_storage(
    profile_dir: &Path,
    host_store: &SqliteTaskStore,
    target_path: &Path,
    options: ConfigureStorageOptions,
) -> Result<HouseholdStatus, HouseholdError> {
    if !options.confirm {
        return Err(HouseholdError::new(
            "household_confirmation_required",
            "Changing the household storage location requires explicit confirmation.",
        ));
    }
    std::fs::create_dir_all(profile_dir)
        .map_err(|error| map_io("create profile directory", error))?;
    let mut config = HouseholdLocalConfig::load(profile_dir)?;
    // Dormant profile-local data left behind after adoption is preserved but is not active when
    // this profile already uses portable household storage; switching between independent
    // households is allowed only while that preserved copy is never merged or overwritten.
    let active_portable = config.storage_path.is_some();
    let has_legacy_data = profile_has_household_data(profile_dir, host_store)?;

    let target_exists = target_path.exists();
    let target_manifest = if target_exists {
        if !target_path.is_dir() {
            return Err(HouseholdError::new(
                "household_initialization_refused",
                "The household storage path is not a directory.",
            ));
        }
        if directory_non_empty(target_path)? {
            Some(read_manifest(target_path).map_err(|_| {
                HouseholdError::new(
                    "household_initialization_refused",
                    "The chosen household storage directory contains unrelated data; refusing to initialize or overwrite it.",
                )
            })?)
        } else {
            None
        }
    } else {
        None
    };

    if let Some(_manifest) = target_manifest {
        // Opening an existing household. Never silently merge active profile household data into
        // it. A profile already using portable storage may explicitly check in another
        // independent household; its preserved profile-local copy stays dormant and untouched.
        if has_legacy_data && !active_portable {
            return Err(HouseholdError::new(
                "household_identity_conflict",
                "This profile already contains household data. Opening a different household here would abandon or merge identities; use Move House Out/In instead. Existing data was preserved.",
            ));
        }
        config.storage_path = Some(target_path.to_string_lossy().to_string());
        config.reset_snapshot_state();
        config.save(profile_dir)?;
        let runtime =
            HouseholdRuntime::open_portable(target_path, options.recover_unclean, options.now)?;
        return build_status(profile_dir, &runtime, &config, options.now);
    }

    // Target missing or empty. Adopting profile data requires the explicit --adopt-profile flag;
    // without it, a profile-local household with active data refuses to start a new empty one.
    if has_legacy_data && !active_portable && !options.adopt_profile {
        return Err(HouseholdError::new(
            "household_profile_data_conflict",
            "This profile already has resident/mailbox data. Pass --adopt-profile to migrate it into the new household storage; the profile copy is preserved.",
        ));
    }
    let adopt_profile_data = has_legacy_data && options.adopt_profile;
    if adopt_profile_data {
        let snapshot = {
            let legacy =
                HouseholdRuntime::resolve_legacy(profile_dir, host_store.clone(), options.now)?;
            snapshot::create_snapshot(
                &legacy,
                profile_dir,
                SnapshotKind::PreMigration,
                options.now,
            )?
        };
        let _ = snapshot;
        let staging = staging_sibling(target_path, "adopt")?;
        std::fs::create_dir_all(&staging)
            .map_err(|error| map_io("create adoption staging", error))?;
        let result = (|| -> Result<HouseholdManifest, HouseholdError> {
            let manifest = HouseholdManifest::new(new_household_id(), "Household", options.now);
            package::copy_household_into_directory(
                &host_store.clone(),
                &profile_identity(profile_dir),
                profile_dir,
                &staging,
                &manifest.household_id,
            )?;
            let database = staging.join(HOUSEHOLD_DATABASE_FILE);
            let _store = SqliteTaskStore::open_for_profile(&database, &manifest.household_id)
                .map_err(HouseholdError::from)?;
            verify_quick_check(&_store)?;
            drop(_store);
            atomic_write_json(&staging.join(HOUSEHOLD_MANIFEST_FILE), &manifest)?;
            if target_path.exists() {
                if directory_non_empty(target_path)? {
                    return Err(HouseholdError::new(
                        "household_initialization_refused",
                        "The household storage directory became non-empty during adoption.",
                    ));
                }
                std::fs::remove_dir(target_path)
                    .map_err(|error| map_io("prepare household directory", error))?;
            }
            std::fs::rename(&staging, target_path)
                .map_err(|error| map_io("activate adopted household", error))?;
            sync_dir(target_path.parent().unwrap_or_else(|| Path::new(".")));
            Ok(manifest)
        })();
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&staging);
        }
        let manifest = result?;
        let _ = manifest;
    } else {
        let _ = create_portable_household(target_path, "Household", options.now)?;
    }
    config.storage_path = Some(target_path.to_string_lossy().to_string());
    config.reset_snapshot_state();
    config.save(profile_dir)?;
    let runtime =
        HouseholdRuntime::open_portable(target_path, options.recover_unclean, options.now)?;
    // Preserve an initial verified recovery point for the newly activated household: a
    // pre-migration point when profile data was adopted, otherwise an initial automatic point.
    let initial_kind = if adopt_profile_data {
        SnapshotKind::PreMigration
    } else {
        SnapshotKind::Hourly
    };
    let _ = snapshot::create_snapshot(&runtime, profile_dir, initial_kind, options.now)?;
    let config = HouseholdLocalConfig::load(profile_dir)?;
    build_status(profile_dir, &runtime, &config, options.now)
}

/// Observe the active household without changing it. Runs interrupted-restore recovery first.
pub fn status(
    profile_dir: &Path,
    host_store: &SqliteTaskStore,
    now: i64,
) -> Result<HouseholdStatus, HouseholdError> {
    let recovery = recover_interrupted_migration(profile_dir)?;
    let config = HouseholdLocalConfig::load(profile_dir)?;
    let runtime = HouseholdRuntime::resolve(profile_dir, host_store.clone(), false)?;
    let mut status = build_status(profile_dir, &runtime, &config, now)?;
    if let Some(action) = recovery.action {
        status
            .warnings
            .push(format!("interrupted migration recovery: {action}"));
    }
    Ok(status)
}

/// Observe an already-resolved runtime (keeps the caller's lease and avoids a second open).
pub fn status_with_runtime(
    runtime: &HouseholdRuntime,
    profile_dir: &Path,
    now: i64,
) -> Result<HouseholdStatus, HouseholdError> {
    let config = HouseholdLocalConfig::load(profile_dir)?;
    build_status(profile_dir, runtime, &config, now)
}

pub(crate) fn build_status(
    profile_dir: &Path,
    runtime: &HouseholdRuntime,
    config: &HouseholdLocalConfig,
    now: i64,
) -> Result<HouseholdStatus, HouseholdError> {
    let counts = household_table_counts(&runtime.store)?;
    let (personal_files, personal_bytes) = household_file_stats(&runtime.data_root)?;
    let snapshots = snapshot::snapshot_status(runtime, profile_dir, config, now)?;
    let lease = match &runtime.storage_path {
        Some(root) => lease::lease_status(root),
        None => LeaseStatus::default(),
    };
    let mut warnings = Vec::new();
    warnings.extend(snapshots.warnings.clone());
    if let Some(error) = &config.last_snapshot_error {
        warnings.push(format!("last automatic snapshot failed: {error}"));
    }
    let residents = counts.get("residents").copied().unwrap_or(0) as usize;
    let rooms = counts.get("resident_rooms").copied().unwrap_or(0) as usize;
    let mailboxes = counts.get("mailbox_identities").copied().unwrap_or(0) as usize;
    let messages = counts.get("mailbox_messages").copied().unwrap_or(0) as usize;
    Ok(HouseholdStatus {
        household_id: Some(runtime.household_id.clone()),
        display_name: Some(runtime.manifest.display_name.clone()),
        storage_path: runtime
            .storage_path
            .as_ref()
            .map(|path| path.to_string_lossy().to_string()),
        storage_mode: if runtime.is_portable() {
            "portable"
        } else {
            "profile_local"
        }
        .to_string(),
        household_format_version: runtime.manifest.format_version,
        session_schema_version: SESSION_SCHEMA_VERSION,
        counts: counts.clone(),
        residents,
        rooms,
        mailboxes,
        messages,
        personal_files,
        personal_bytes,
        lease,
        snapshots,
        warnings,
        excluded: HOUSEHOLD_EXCLUDED
            .iter()
            .map(|value| (*value).to_string())
            .collect(),
        unsupported: HOUSEHOLD_UNSUPPORTED
            .iter()
            .map(|value| (*value).to_string())
            .collect(),
    })
}

#[derive(Clone, Debug, Serialize)]
pub struct HouseholdStatus {
    pub household_id: Option<String>,
    pub display_name: Option<String>,
    pub storage_path: Option<String>,
    pub storage_mode: String,
    pub household_format_version: u32,
    pub session_schema_version: u32,
    pub counts: BTreeMap<String, u64>,
    pub residents: usize,
    pub rooms: usize,
    pub mailboxes: usize,
    pub messages: usize,
    pub personal_files: u64,
    pub personal_bytes: u64,
    pub lease: LeaseStatus,
    pub snapshots: SnapshotStatus,
    pub warnings: Vec<String>,
    pub excluded: Vec<String>,
    pub unsupported: Vec<String>,
}

/// Recover an interrupted restore/migration marker. Completed restores are activated; incomplete
/// staging areas are removed and the previous clean state is preserved.
pub fn recover_interrupted_migration(
    profile_dir: &Path,
) -> Result<MigrationRecovery, HouseholdError> {
    let marker_path = restore_marker_path(profile_dir);
    let Some(marker) = read_json_existing::<RestoreMarker>(&marker_path)? else {
        return Ok(MigrationRecovery { action: None });
    };
    let target_manifest = read_manifest(&marker.target_storage).ok();
    if let Some(manifest) = target_manifest
        && manifest.household_id == marker.household_id
    {
        let mut config = HouseholdLocalConfig::load(profile_dir)?;
        config.storage_path = Some(marker.target_storage.to_string_lossy().to_string());
        config.reset_snapshot_state();
        config.save(profile_dir)?;
        let _ = std::fs::remove_file(&marker_path);
        if marker.stage_path.exists() {
            let _ = std::fs::remove_dir_all(&marker.stage_path);
        }
        return Ok(MigrationRecovery {
            action: Some("completed interrupted restore and activated the household".to_string()),
        });
    }
    // Incomplete target: remove only the clearly-owned staging directory, never anything else.
    if marker.stage_path.is_file_name_prefixed_with_restore() && marker.stage_path.exists() {
        let _ = std::fs::remove_dir_all(&marker.stage_path);
    }
    let _ = std::fs::remove_file(&marker_path);
    Ok(MigrationRecovery {
        action: Some(
            "rolled back incomplete restore; previous profile state preserved".to_string(),
        ),
    })
}

trait RestoreStagePathExt {
    fn is_file_name_prefixed_with_restore(&self) -> bool;
}

impl RestoreStagePathExt for PathBuf {
    fn is_file_name_prefixed_with_restore(&self) -> bool {
        self.file_name()
            .map(|name| name.to_string_lossy().contains(".restore-"))
            .unwrap_or(false)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct MigrationRecovery {
    pub action: Option<String>,
}

/// Explicit recovery: completes interrupted migration markers, clears stale lease participants
/// only after SQLite integrity succeeds, and returns the recovered status.
pub fn recover(
    profile_dir: &Path,
    host_store: &SqliteTaskStore,
    now: i64,
) -> Result<HouseholdStatus, HouseholdError> {
    std::fs::create_dir_all(profile_dir)
        .map_err(|error| map_io("create profile directory", error))?;
    let recovery = recover_interrupted_migration(profile_dir)?;
    let config = HouseholdLocalConfig::load(profile_dir)?;
    let runtime = if let Some(path) = config.storage_path.as_deref() {
        HouseholdRuntime::open_portable(&PathBuf::from(path), true, now)?
    } else {
        HouseholdRuntime::resolve_legacy(profile_dir, host_store.clone(), now)?
    };
    verify_household_integrity(&runtime)?;
    let mut status = build_status(profile_dir, &runtime, &config, now)?;
    if let Some(action) = recovery.action {
        status
            .warnings
            .push(format!("recovered interrupted migration: {action}"));
    }
    Ok(status)
}

/// Copy and rebind a profile-local household into a new portable directory (used by adoption and
/// tests). The caller owns staging directory lifecycle.
pub fn household_file_stats(data_root: &Path) -> Result<(u64, u64), HouseholdError> {
    let personal = data_root.join(HOUSEHOLD_RESIDENCE_DIR);
    if !personal.exists() {
        return Ok((0, 0));
    }
    let mut files = 0u64;
    let mut bytes = 0u64;
    let mut stack = vec![personal];
    while let Some(directory) = stack.pop() {
        let entries =
            std::fs::read_dir(&directory).map_err(|error| map_io("scan personal files", error))?;
        for entry in entries {
            let entry = entry.map_err(|error| map_io("scan personal files", error))?;
            let metadata = std::fs::symlink_metadata(entry.path())
                .map_err(|error| map_io("inspect personal file", error))?;
            if metadata.file_type().is_symlink() {
                return Err(HouseholdError::new(
                    "household_unsafe_path",
                    "A symbolic link was found in personal storage; refusing to count or copy it.",
                ));
            }
            if metadata.is_dir() {
                stack.push(entry.path());
            } else if metadata.is_file() {
                files += 1;
                bytes += metadata.len();
            }
        }
    }
    Ok((files, bytes))
}

/// SHA-256 of bytes as lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hash_bytes(bytes, Algorithm::Sha256)
}

/// State fingerprint used for automatic snapshot change detection: household database content,
/// personal file metadata and SOUL profile bytes. It is an observation hint for deciding whether
/// a snapshot is needed; each snapshot still contains full verified content.
pub fn state_fingerprint(runtime: &HouseholdRuntime) -> Result<String, HouseholdError> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(runtime.household_id.as_bytes());
    bytes.extend_from_slice(runtime.manifest.record_digest.as_bytes());
    for table in HOUSEHOLD_TABLES {
        bytes.extend_from_slice(table.as_bytes());
        let mut rows: Vec<String> = runtime
            .store
            .database()
            .read(|connection| {
                let mut statement = connection
                    .prepare(&format!("SELECT rowid, * FROM {table} ORDER BY rowid"))
                    .map_err(crate::session_store::map_sql_error)?;
                let column_count = statement.column_count();
                let mut rows = Vec::new();
                let mapped = statement
                    .query_map([], |row| {
                        let mut values = Vec::new();
                        for index in 0..column_count {
                            let value: rusqlite::types::Value = row.get(index)?;
                            values.push(format!("{value:?}"));
                        }
                        Ok(values.join("\u{1f}"))
                    })
                    .map_err(crate::session_store::map_sql_error)?;
                for row in mapped {
                    rows.push(row.map_err(crate::session_store::map_sql_error)?);
                }
                Ok(rows)
            })
            .map_err(HouseholdError::from)?;
        rows.sort();
        for row in rows {
            bytes.extend_from_slice(row.as_bytes());
            bytes.push(0);
        }
    }
    // Personal files: path, size and modification time (content hash is in every snapshot).
    let personal = runtime.personal_root();
    let mut entries: Vec<(String, u64, u64)> = Vec::new();
    if personal.exists() {
        let mut stack = vec![personal.clone()];
        while let Some(directory) = stack.pop() {
            for entry in std::fs::read_dir(&directory)
                .map_err(|error| map_io("scan personal files", error))?
            {
                let entry = entry.map_err(|error| map_io("scan personal files", error))?;
                let metadata = std::fs::symlink_metadata(entry.path())
                    .map_err(|error| map_io("inspect personal file", error))?;
                if metadata.file_type().is_symlink() {
                    return Err(HouseholdError::new(
                        "household_unsafe_path",
                        "A symbolic link was found in personal storage; refusing to fingerprint it.",
                    ));
                }
                let relative = entry
                    .path()
                    .strip_prefix(&personal)
                    .unwrap_or(&entry.path())
                    .to_string_lossy()
                    .to_string();
                if metadata.is_dir() {
                    entries.push((format!("d:{relative}"), 0, 0));
                    stack.push(entry.path());
                } else if metadata.is_file() {
                    let modified = metadata
                        .modified()
                        .ok()
                        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|duration| duration.as_secs())
                        .unwrap_or(0);
                    entries.push((format!("f:{relative}"), metadata.len(), modified));
                }
            }
        }
    }
    entries.sort();
    for (path, size, modified) in entries {
        bytes.extend_from_slice(format!("{path}:{size}:{modified}").as_bytes());
        bytes.push(0);
    }
    let soul = runtime.soul_path();
    if soul.is_file() {
        let data = std::fs::read(&soul).map_err(|error| map_io("read SOUL profiles", error))?;
        bytes.extend_from_slice(&data);
    }
    Ok(sha256_hex(&bytes))
}

#[cfg(test)]
mod tests;
