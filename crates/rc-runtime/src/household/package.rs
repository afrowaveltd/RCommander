//! Portable household package: versioned ZIP with a precise manifest, SHA-256 integrity for every
//! member, schema compatibility metadata and safe staging-based restore (Move House Out / In).

use super::{
    HOUSEHOLD_DATABASE_FILE, HOUSEHOLD_EXCLUDED, HOUSEHOLD_FORMAT_VERSION, HOUSEHOLD_MANIFEST_FILE,
    HOUSEHOLD_PACKAGE_FORMAT, HOUSEHOLD_PACKAGE_VERSION, HOUSEHOLD_RESIDENCE_DIR,
    HOUSEHOLD_SOUL_FILE, HOUSEHOLD_TABLES, HOUSEHOLD_UNSUPPORTED, HouseholdError,
    HouseholdManifest, HouseholdRuntime, RestoreMarker, atomic_write_json, household_table_counts,
    profile_has_household_data, read_manifest, recover_interrupted_migration, restore_marker_path,
    sha256_hex, verify_quick_check,
};
use crate::durable_tasks::SqliteTaskStore;
use crate::session_store::{SESSION_SCHEMA_VERSION, map_sql_error};
use rc_core::checksum::{Algorithm, hash_bytes};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, Transaction, params_from_iter};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

const MAX_PACKAGE_ENTRIES: usize = 50_000;
const MAX_EXTRACTED_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const MAX_ENTRY_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const MIN_RESTORE_MARGIN_BYTES: u64 = 16 * 1024 * 1024;
const MAX_JSON_CAPTURE: u64 = 4 * 1024 * 1024;

#[cfg(test)]
thread_local! {
    static FAIL_NEXT_EXPORT_AFTER_WRITE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub fn test_only_fail_next_export_after_write() {
    FAIL_NEXT_EXPORT_AFTER_WRITE.with(|slot| slot.set(true));
}

#[cfg(test)]
fn export_failure_injected() -> bool {
    FAIL_NEXT_EXPORT_AFTER_WRITE.with(|slot| slot.replace(false))
}

#[cfg(not(test))]
fn export_failure_injected() -> bool {
    false
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PackageFileEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PackageContents {
    pub database: String,
    pub tables: BTreeMap<String, u64>,
    pub files: Vec<PackageFileEntry>,
    pub directories: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PackageManifest {
    pub format: String,
    pub format_version: u32,
    pub package_id: String,
    pub created_at: i64,
    pub household_id: String,
    pub display_name: String,
    pub household_created_at: i64,
    pub household_format_version: u32,
    pub source_session_schema_version: u32,
    pub contents: PackageContents,
    pub excluded: Vec<String>,
    pub unsupported: Vec<String>,
    #[serde(default)]
    pub snapshot_kind: Option<String>,
    #[serde(default)]
    pub state_fingerprint: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PackageVerification {
    pub valid: bool,
    pub package_sha256: String,
    pub package_bytes: u64,
    pub format: String,
    pub format_version: u32,
    pub package_id: String,
    pub created_at: i64,
    pub household_id: String,
    pub display_name: String,
    pub household_created_at: i64,
    pub session_schema_version: u32,
    pub compatible: bool,
    pub tables: BTreeMap<String, u64>,
    pub files: u64,
    pub directories: u64,
    pub extracted_bytes: u64,
    pub snapshot_kind: Option<String>,
    pub state_fingerprint: Option<String>,
    pub excluded: Vec<String>,
    pub unsupported: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RestorePreview {
    pub verification: PackageVerification,
    pub target_profile: String,
    pub target_storage: String,
    pub target_clean: bool,
    pub conflicts: Vec<String>,
    pub can_restore: bool,
    pub requirements: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RestoreReceipt {
    pub household_id: String,
    pub display_name: String,
    pub target_storage: String,
    pub package_sha256: String,
    pub restored_tables: BTreeMap<String, u64>,
    pub restored_files: u64,
    pub restored_directories: u64,
    pub restored_bytes: u64,
    pub source_package_untouched: bool,
    pub previous_profile_preserved: bool,
    pub activated: bool,
    pub created_at: i64,
}

#[derive(Clone, Debug)]
pub struct RestoreOptions {
    pub target_storage: Option<PathBuf>,
    pub confirm: bool,
    pub now: i64,
    /// Test seam: override available bytes instead of querying the target volume.
    #[doc(hidden)]
    pub available_bytes_override: Option<u64>,
}

fn package_error(message: impl Into<String>) -> HouseholdError {
    HouseholdError::new("household_package_invalid", message)
}

fn unsafe_archive(message: impl Into<String>) -> HouseholdError {
    HouseholdError::new("household_archive_unsafe", message)
}

fn validate_entry_name(name: &str) -> Result<(), HouseholdError> {
    if name.is_empty() || name.len() > 512 {
        return Err(unsafe_archive("Archive entry name is empty or too long."));
    }
    if name.starts_with('/') || name.contains('\\') || name.contains('\0') || name.contains(':') {
        return Err(unsafe_archive(
            "Archive entry uses an absolute, device or unsafe path.",
        ));
    }
    if name.chars().any(|c| c.is_control()) {
        return Err(unsafe_archive("Archive entry contains control characters."));
    }
    let trimmed = name.strip_suffix('/').unwrap_or(name);
    for part in trimmed.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(unsafe_archive(
                "Archive entry uses a traversal or empty path component.",
            ));
        }
    }
    let allowed = name == "manifest.json"
        || name == "manifest.sha256"
        || name == HOUSEHOLD_MANIFEST_FILE
        || name == format!("data/{HOUSEHOLD_DATABASE_FILE}")
        || name == format!("data/{HOUSEHOLD_SOUL_FILE}")
        || name.starts_with(&format!("data/{HOUSEHOLD_RESIDENCE_DIR}/"));
    if !allowed {
        return Err(unsafe_archive(format!(
            "Unexpected archive member `{name}`; only manifest and household data are allowed."
        )));
    }
    Ok(())
}

fn is_symlink_entry<R: Read + ?Sized>(entry: &zip::read::ZipFile<'_, R>) -> bool {
    entry
        .unix_mode()
        .map(|mode| mode & 0o170000 == 0o120000)
        .unwrap_or(false)
}

fn zip_entry_name<R: Read + ?Sized>(
    entry: &zip::read::ZipFile<'_, R>,
) -> Result<String, HouseholdError> {
    entry
        .name()
        .map(|name| name.to_string())
        .map_err(|_| package_error("Package entry name is not valid UTF-8."))
}

fn hash_file(path: &Path) -> Result<(u64, String), HouseholdError> {
    let mut file = File::open(path).map_err(|error| {
        HouseholdError::new(
            "household_io_error",
            format!("could not read {path:?}: {error}"),
        )
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buffer).map_err(|error| {
            HouseholdError::new(
                "household_io_error",
                format!("could not read {path:?}: {error}"),
            )
        })?;
        if read == 0 {
            break;
        }
        total += read as u64;
        hasher.update(&buffer[..read]);
    }
    Ok((total, hex_digest(hasher.finalize())))
}

fn hash_reader<R: Read>(reader: &mut R, limit: u64) -> Result<(u64, String), HouseholdError> {
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = reader.read(&mut buffer).map_err(|error| {
            HouseholdError::new(
                "household_io_error",
                format!("archive read failed: {error}"),
            )
        })?;
        if read == 0 {
            break;
        }
        total += read as u64;
        if total > limit {
            return Err(package_error("Archive member is larger than declared."));
        }
        hasher.update(&buffer[..read]);
    }
    Ok((total, hex_digest(hasher.finalize())))
}

fn hex_digest(bytes: impl AsRef<[u8]>) -> String {
    bytes
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn validate_manifest(manifest: &PackageManifest) -> Result<(), HouseholdError> {
    if manifest.format != HOUSEHOLD_PACKAGE_FORMAT {
        return Err(package_error(
            "This file is not a RCommander household package.",
        ));
    }
    if manifest.format_version > HOUSEHOLD_PACKAGE_VERSION {
        return Err(HouseholdError::new(
            "household_package_unsupported",
            "The household package was written by a newer format version.",
        ));
    }
    super::validate_household_id(&manifest.household_id)?;
    if manifest.contents.database != format!("data/{HOUSEHOLD_DATABASE_FILE}") {
        return Err(package_error(
            "Package manifest names an unexpected database path.",
        ));
    }
    if manifest.source_session_schema_version > SESSION_SCHEMA_VERSION {
        return Err(HouseholdError::new(
            "household_package_unsupported",
            format!(
                "Package needs schema {} but this build supports up to {}.",
                manifest.source_session_schema_version, SESSION_SCHEMA_VERSION
            ),
        ));
    }
    if manifest.household_format_version > HOUSEHOLD_FORMAT_VERSION {
        return Err(HouseholdError::new(
            "household_package_unsupported",
            "Package needs a newer household format version.",
        ));
    }
    for file in &manifest.contents.files {
        validate_entry_name(&file.path)?;
        if !file.path.starts_with("data/") {
            return Err(package_error(
                "Package file list contains a non-data entry.",
            ));
        }
    }
    for directory in &manifest.contents.directories {
        if !directory.starts_with(&format!("data/{HOUSEHOLD_RESIDENCE_DIR}/"))
            || !directory.ends_with('/')
        {
            return Err(unsafe_archive(
                "Package directory list contains an unsafe path.",
            ));
        }
        validate_entry_name(directory)?;
    }
    Ok(())
}

/// Compatibility of a package's declared table counts with the current migrated schema. New
/// household-owned tables that did not exist in an older package (for example memory tables in
/// 2E.11 packages) are allowed only when the migrated current count is zero, so an older package
/// can never hide or inject rows in newer tables.
fn tables_compatible(declared: &BTreeMap<String, u64>, actual: &BTreeMap<String, u64>) -> bool {
    for (table, expected) in declared {
        if actual.get(table) != Some(expected) {
            return false;
        }
    }
    for (table, count) in actual {
        if !declared.contains_key(table) && *count != 0 {
            return false;
        }
    }
    true
}

fn read_zip_member<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    index: usize,
    limit: u64,
) -> Result<Vec<u8>, HouseholdError> {
    let mut entry = archive
        .by_index(index)
        .map_err(|_| package_error("Package archive member could not be read."))?;
    if is_symlink_entry(&entry) {
        return Err(unsafe_archive("Package contains a symbolic link entry."));
    }
    let mut bytes = Vec::new();
    entry
        .by_ref()
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| package_error("Package archive member could not be decompressed."))?;
    if bytes.len() as u64 > limit {
        return Err(package_error(
            "Package archive member exceeds the safe size limit.",
        ));
    }
    Ok(bytes)
}

/// Verify a portable household package without modifying it or the profile.
pub fn verify_package(path: &Path) -> Result<PackageVerification, HouseholdError> {
    let (package_bytes, package_sha256) = hash_file(path)?;
    let file = File::open(path).map_err(|error| {
        HouseholdError::new(
            "household_package_invalid",
            format!("Household package could not be opened: {error}"),
        )
    })?;
    let mut archive = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|_| package_error("Household package is not a valid archive."))?;
    let entry_count = archive.len();
    if entry_count == 0 || entry_count > MAX_PACKAGE_ENTRIES {
        return Err(package_error(
            "Household package has an unsupported number of entries.",
        ));
    }
    let mut seen = BTreeSet::new();
    let mut total_declared = 0u64;
    let mut manifest_index = None;
    let mut manifest_hash_index = None;
    let mut household_manifest_index = None;
    for index in 0..entry_count {
        let entry = archive
            .by_index_raw(index)
            .map_err(|_| package_error("Household package directory is corrupt."))?;
        let name = zip_entry_name(&entry)?;
        validate_entry_name(&name)?;
        if !seen.insert(name.clone()) {
            return Err(unsafe_archive(
                "Household package contains duplicate entries.",
            ));
        }
        if is_symlink_entry(&entry) {
            return Err(unsafe_archive(
                "Household package contains a symbolic link entry.",
            ));
        }
        if let Some(mode) = entry.unix_mode() {
            let kind = mode & 0o170000;
            if kind != 0 && kind != 0o100000 && kind != 0o040000 {
                return Err(unsafe_archive(
                    "Household package contains a non-regular entry.",
                ));
            }
        }
        let size = entry.size();
        total_declared = total_declared.saturating_add(size);
        if size > MAX_ENTRY_BYTES || total_declared > MAX_EXTRACTED_BYTES {
            return Err(package_error(
                "Household package exceeds the bounded extraction size.",
            ));
        }
        if name == "manifest.json" {
            manifest_index = Some(index);
        } else if name == "manifest.sha256" {
            manifest_hash_index = Some(index);
        } else if name == HOUSEHOLD_MANIFEST_FILE {
            household_manifest_index = Some(index);
        }
    }
    let manifest_index =
        manifest_index.ok_or_else(|| package_error("Package manifest is missing."))?;
    let manifest_hash_index =
        manifest_hash_index.ok_or_else(|| package_error("Package manifest digest is missing."))?;
    let household_manifest_index = household_manifest_index
        .ok_or_else(|| package_error("Package household manifest is missing."))?;
    let manifest_bytes = read_zip_member(&mut archive, manifest_index, MAX_JSON_CAPTURE)?;
    let digest_bytes = read_zip_member(&mut archive, manifest_hash_index, 256)?;
    let declared_digest = String::from_utf8_lossy(&digest_bytes).trim().to_string();
    if declared_digest != sha256_hex(&manifest_bytes) {
        return Err(package_error(
            "Package manifest integrity digest does not match.",
        ));
    }
    let manifest: PackageManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|_| package_error("Package manifest is invalid."))?;
    validate_manifest(&manifest)?;

    let household_manifest_bytes =
        read_zip_member(&mut archive, household_manifest_index, MAX_JSON_CAPTURE)?;
    let household_manifest: HouseholdManifest =
        serde_json::from_slice(&household_manifest_bytes)
            .map_err(|_| package_error("Package household manifest is invalid."))?;
    household_manifest.validate()?;
    if household_manifest.household_id != manifest.household_id
        || household_manifest.display_name != manifest.display_name
        || household_manifest.created_at != manifest.household_created_at
    {
        return Err(package_error(
            "Package household manifest does not match the package manifest.",
        ));
    }

    let files_expected: BTreeMap<String, PackageFileEntry> = manifest
        .contents
        .files
        .iter()
        .map(|file| (file.path.clone(), file.clone()))
        .collect();
    let mut allowed_data_dirs: BTreeSet<String> =
        manifest.contents.directories.iter().cloned().collect();
    for file in manifest.contents.files.iter() {
        let mut parent = Path::new(&file.path).parent();
        while let Some(directory) = parent {
            let text = directory.to_string_lossy().replace('\\', "/");
            if text.starts_with(&format!("data/{HOUSEHOLD_RESIDENCE_DIR}")) {
                allowed_data_dirs.insert(format!("{text}/"));
            }
            parent = directory.parent();
        }
    }
    let mut data_entries = BTreeSet::new();
    for index in 0..entry_count {
        let entry = archive
            .by_index_raw(index)
            .map_err(|_| package_error("Household package directory is corrupt."))?;
        let name = zip_entry_name(&entry)?;
        if name == "manifest.json" || name == "manifest.sha256" || name == HOUSEHOLD_MANIFEST_FILE {
            continue;
        }
        if name.ends_with('/') {
            if !allowed_data_dirs.contains(&name) {
                return Err(unsafe_archive(
                    "Household package contains an undeclared directory entry.",
                ));
            }
            continue;
        }
        if !files_expected.contains_key(&name) {
            return Err(package_error(format!(
                "Household package contains an undeclared file `{name}`."
            )));
        }
        data_entries.insert(name);
    }
    if data_entries.len() != files_expected.len() {
        return Err(package_error(
            "Household package is missing declared data files.",
        ));
    }

    // Read every data member, verify size and digest, and keep only the database bytes on disk
    // for SQLite verification.
    let temp_dir = std::env::temp_dir().join(format!(
        "rcommander-household-verify-{}",
        rc_core::random::random_hex(8)
    ));
    std::fs::create_dir_all(&temp_dir).map_err(|error| {
        HouseholdError::new(
            "household_io_error",
            format!("temporary directory failed: {error}"),
        )
    })?;
    let temp_database = temp_dir.join(HOUSEHOLD_DATABASE_FILE);
    let mut extracted_bytes = 0u64;
    let mut verified_files = 0u64;
    let verify_result = (|| -> Result<(), HouseholdError> {
        for index in 0..entry_count {
            let name = {
                let entry = archive
                    .by_index_raw(index)
                    .map_err(|_| package_error("Household package directory is corrupt."))?;
                zip_entry_name(&entry)?
            };
            if name == "manifest.json"
                || name == "manifest.sha256"
                || name == HOUSEHOLD_MANIFEST_FILE
                || name.ends_with('/')
            {
                continue;
            }
            let expected = files_expected
                .get(&name)
                .ok_or_else(|| package_error("Undeclared package member."))?;
            if name == format!("data/{HOUSEHOLD_DATABASE_FILE}") {
                let mut entry = archive
                    .by_index(index)
                    .map_err(|_| package_error("Package database member could not be read."))?;
                if is_symlink_entry(&entry) {
                    return Err(unsafe_archive("Package contains a symbolic link entry."));
                }
                let mut output = BufWriter::new(File::create(&temp_database).map_err(|error| {
                    HouseholdError::new(
                        "household_io_error",
                        format!("could not stage package database: {error}"),
                    )
                })?);
                let mut hasher = Sha256::new();
                let mut buffer = [0u8; 64 * 1024];
                let mut size = 0u64;
                loop {
                    let read = entry.read(&mut buffer).map_err(|_| {
                        package_error("Package database member could not be decompressed.")
                    })?;
                    if read == 0 {
                        break;
                    }
                    size += read as u64;
                    if size > expected.size || size > MAX_ENTRY_BYTES {
                        return Err(package_error(
                            "Package database member size does not match.",
                        ));
                    }
                    hasher.update(&buffer[..read]);
                    output.write_all(&buffer[..read]).map_err(|error| {
                        HouseholdError::new(
                            "household_io_error",
                            format!("could not stage package database: {error}"),
                        )
                    })?;
                }
                output.flush().map_err(|error| {
                    HouseholdError::new(
                        "household_io_error",
                        format!("could not flush database: {error}"),
                    )
                })?;
                if size != expected.size || hex_digest(hasher.finalize()) != expected.sha256 {
                    return Err(package_error("Package database integrity check failed."));
                }
                extracted_bytes += size;
                verified_files += 1;
            } else {
                let mut entry = archive
                    .by_index(index)
                    .map_err(|_| package_error("Package member could not be read."))?;
                if is_symlink_entry(&entry) {
                    return Err(unsafe_archive("Package contains a symbolic link entry."));
                }
                let (size, digest) = hash_reader(&mut entry, expected.size)?;
                if size != expected.size || digest != expected.sha256 {
                    return Err(package_error(output_member_mismatch(&name)));
                }
                extracted_bytes += size;
                verified_files += 1;
            }
        }
        let store =
            SqliteTaskStore::open_or_create(&temp_database).map_err(HouseholdError::from)?;
        let stored_schema = store.schema_version().map_err(HouseholdError::from)?;
        let stored_profile: Option<String> = store
            .database()
            .read(|connection| {
                connection
                    .query_row(
                        "SELECT value FROM session_meta WHERE key = 'profile_id'",
                        [],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sql_error)
            })
            .map_err(HouseholdError::from)?;
        if stored_profile.as_deref() != Some(manifest.household_id.as_str()) {
            return Err(HouseholdError::new(
                "household_identity_conflict",
                "Package database identity does not match its household manifest.",
            ));
        }
        if stored_schema > SESSION_SCHEMA_VERSION {
            return Err(HouseholdError::new(
                "household_package_unsupported",
                "Package database schema is newer than this build supports.",
            ));
        }
        verify_quick_check(&store)?;
        let counts = household_table_counts(&store)?;
        if !tables_compatible(&manifest.contents.tables, &counts) {
            return Err(package_error(
                "Package table counts do not match the manifest.",
            ));
        }
        let non_household = store
            .database()
            .read(|connection| {
                let mut statement = connection
                    .prepare(
                        "SELECT name FROM sqlite_master WHERE type = 'table' \
                         AND name NOT LIKE 'sqlite_%' AND name != 'session_meta'",
                    )
                    .map_err(map_sql_error)?;
                let names: Vec<String> = statement
                    .query_map([], |row| row.get(0))
                    .map_err(map_sql_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_error)?;
                Ok(names
                    .into_iter()
                    .filter(|name| !HOUSEHOLD_TABLES.contains(&name.as_str()))
                    .filter(|name| {
                        let count: i64 = connection
                            .query_row(&format!("SELECT COUNT(*) FROM \"{name}\""), [], |row| {
                                row.get(0)
                            })
                            .unwrap_or(0);
                        count > 0
                    })
                    .collect::<Vec<_>>())
            })
            .map_err(HouseholdError::from)?;
        if !non_household.is_empty() {
            return Err(package_error(
                "Package contains non-household state; refusing to import it as a household backup.",
            ));
        }
        store
            .database()
            .read(|connection| {
                verify_household_tables(connection, &manifest.household_id).map_err(|error| {
                    crate::session_store::StorageError::Corrupt(error.message().to_string())
                })
            })
            .map_err(HouseholdError::from)?;
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&temp_dir);
    verify_result?;

    Ok(PackageVerification {
        valid: true,
        package_sha256,
        package_bytes,
        format: manifest.format.clone(),
        format_version: manifest.format_version,
        package_id: manifest.package_id.clone(),
        created_at: manifest.created_at,
        household_id: manifest.household_id.clone(),
        display_name: manifest.display_name.clone(),
        household_created_at: manifest.household_created_at,
        session_schema_version: manifest.source_session_schema_version,
        compatible: true,
        tables: manifest.contents.tables.clone(),
        files: verified_files,
        directories: manifest.contents.directories.len() as u64,
        extracted_bytes,
        snapshot_kind: manifest.snapshot_kind.clone(),
        state_fingerprint: manifest.state_fingerprint.clone(),
        excluded: manifest.excluded.clone(),
        unsupported: manifest.unsupported.clone(),
    })
}

fn output_member_mismatch(name: &str) -> String {
    format!("Package member `{name}` failed its size or integrity check.")
}

use rusqlite::OptionalExtension;

/// Validate every sealed household record in a connection: JSON digest and identity binding.
pub fn verify_household_tables(
    connection: &Connection,
    expected_profile_id: &str,
) -> Result<(), HouseholdError> {
    for table in HOUSEHOLD_TABLES {
        let columns = table_columns(connection, table)?;
        if columns.is_empty() {
            return Err(HouseholdError::new(
                "household_corrupt",
                "A household table is missing from the database.",
            ));
        }
        let select = columns
            .iter()
            .map(|column| format!("\"{column}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let mut statement = connection
            .prepare(&format!("SELECT {select} FROM \"{table}\""))
            .map_err(map_sql_error)?;
        let profile_index = columns.iter().position(|column| column == "profile_id");
        let json_index = columns.iter().position(|column| column == "record_json");
        let mut rows = statement.query([]).map_err(map_sql_error)?;
        while let Some(row) = rows.next().map_err(map_sql_error)? {
            if let Some(index) = profile_index {
                let value: String = row.get(index).map_err(map_sql_error)?;
                if value != expected_profile_id {
                    return Err(HouseholdError::new(
                        "household_identity_conflict",
                        "A household record belongs to a different profile/household identity.",
                    ));
                }
            }
            if let Some(index) = json_index {
                let json: String = row.get(index).map_err(map_sql_error)?;
                let object: serde_json::Value = serde_json::from_str(&json).map_err(|_| {
                    HouseholdError::new("household_corrupt", "A household record JSON is invalid.")
                })?;
                let Some(map) = object.as_object() else {
                    return Err(HouseholdError::new(
                        "household_corrupt",
                        "A household record JSON is not an object.",
                    ));
                };
                if map.contains_key("profile_id")
                    && map.get("profile_id").and_then(|value| value.as_str())
                        != Some(expected_profile_id)
                {
                    return Err(HouseholdError::new(
                        "household_identity_conflict",
                        "A household record is bound to another profile/household identity.",
                    ));
                }
                let Some(declared) = map.get("record_digest").and_then(|value| value.as_str())
                else {
                    return Err(HouseholdError::new(
                        "household_corrupt",
                        format!("A household record in `{table}` has no integrity digest."),
                    ));
                };
                let mut unsigned = map.clone();
                unsigned.remove("record_digest");
                let digest = hash_bytes(
                    &serde_json::to_vec(&serde_json::Value::Object(unsigned)).unwrap_or_default(),
                    Algorithm::Sha256,
                );
                if digest != declared {
                    return Err(HouseholdError::new(
                        "household_corrupt",
                        "A household record failed its integrity check.",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn table_columns(connection: &Connection, table: &str) -> Result<Vec<String>, HouseholdError> {
    let mut statement = connection
        .prepare(&format!("PRAGMA table_info(\"{table}\")"))
        .map_err(map_sql_error)?;
    let names = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(map_sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql_error)?;
    Ok(names)
}

fn copy_household_tables(
    source: &Connection,
    destination: &Transaction<'_>,
    destination_profile_id: &str,
) -> Result<BTreeMap<String, u64>, HouseholdError> {
    let mut counts = BTreeMap::new();
    for table in HOUSEHOLD_TABLES {
        let columns = table_columns(source, table)?;
        if columns.is_empty() {
            return Err(HouseholdError::new(
                "household_corrupt",
                format!("Household table `{table}` is missing from the source database."),
            ));
        }
        let select = columns
            .iter()
            .map(|column| format!("\"{column}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let placeholders = (1..=columns.len())
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let insert_sql = format!("INSERT INTO \"{table}\" ({select}) VALUES ({placeholders})");
        let profile_index = columns.iter().position(|column| column == "profile_id");
        let digest_index = columns.iter().position(|column| column == "record_digest");
        let json_index = columns.iter().position(|column| column == "record_json");
        let mut statement = source
            .prepare(&format!("SELECT {select} FROM \"{table}\""))
            .map_err(map_sql_error)?;
        let mut rows = statement.query([]).map_err(map_sql_error)?;
        let mut count = 0u64;
        while let Some(row) = rows.next().map_err(map_sql_error)? {
            let mut values: Vec<SqlValue> = Vec::with_capacity(columns.len());
            for index in 0..columns.len() {
                values.push(row.get(index).map_err(map_sql_error)?);
            }
            if let Some(index) = profile_index {
                values[index] = SqlValue::Text(destination_profile_id.to_string());
            }
            if let Some(index) = json_index {
                let SqlValue::Text(json) = &values[index] else {
                    return Err(HouseholdError::new(
                        "household_corrupt",
                        "A household record JSON column is not text.",
                    ));
                };
                let object: serde_json::Value = serde_json::from_str(json).map_err(|_| {
                    HouseholdError::new("household_corrupt", "A household record JSON is invalid.")
                })?;
                let Some(map) = object.as_object() else {
                    return Err(HouseholdError::new(
                        "household_corrupt",
                        "A household record JSON is not an object.",
                    ));
                };
                let declared = map
                    .get("record_digest")
                    .and_then(|value| value.as_str())
                    .ok_or_else(|| {
                        HouseholdError::new(
                            "household_corrupt",
                            format!("A household record in `{table}` has no integrity digest."),
                        )
                    })?
                    .to_string();
                let mut unsigned = map.clone();
                unsigned.remove("record_digest");
                let original_digest = hash_bytes(
                    &serde_json::to_vec(&serde_json::Value::Object(unsigned.clone()))
                        .unwrap_or_default(),
                    Algorithm::Sha256,
                );
                if original_digest != declared {
                    return Err(HouseholdError::new(
                        "household_corrupt",
                        "A household record failed its integrity check during export.",
                    ));
                }
                let mut rebound_digest = declared;
                if unsigned.contains_key("profile_id") {
                    unsigned.insert(
                        "profile_id".to_string(),
                        serde_json::Value::String(destination_profile_id.to_string()),
                    );
                    // Memory versions embed a sealed memory snapshot that also carries the
                    // household/profile binding; rebind it before sealing the outer version.
                    if let Some(snapshot) = unsigned
                        .get_mut("snapshot")
                        .and_then(serde_json::Value::as_object_mut)
                        && snapshot.contains_key("profile_id")
                    {
                        snapshot.insert(
                            "profile_id".to_string(),
                            serde_json::Value::String(destination_profile_id.to_string()),
                        );
                        let mut snapshot_unsigned = snapshot.clone();
                        snapshot_unsigned.remove("record_digest");
                        let snapshot_digest = hash_bytes(
                            &serde_json::to_vec(&serde_json::Value::Object(snapshot_unsigned))
                                .unwrap_or_default(),
                            Algorithm::Sha256,
                        );
                        snapshot.insert(
                            "record_digest".to_string(),
                            serde_json::Value::String(snapshot_digest),
                        );
                    }
                    rebound_digest = hash_bytes(
                        &serde_json::to_vec(&serde_json::Value::Object(unsigned.clone()))
                            .unwrap_or_default(),
                        Algorithm::Sha256,
                    );
                }
                unsigned.insert(
                    "record_digest".to_string(),
                    serde_json::Value::String(rebound_digest.clone()),
                );
                if let Some(index) = digest_index {
                    values[index] = SqlValue::Text(rebound_digest);
                }
                values[index] = SqlValue::Text(
                    serde_json::to_string(&serde_json::Value::Object(unsigned)).map_err(|_| {
                        HouseholdError::new("household_corrupt", "Record serialization failed.")
                    })?,
                );
            }
            destination
                .execute(&insert_sql, params_from_iter(values))
                .map_err(map_sql_error)?;
            count += 1;
        }
        counts.insert((*table).to_string(), count);
    }
    // Ensure the destination did not contain rows for these tables before copying.
    let total: i64 = destination
        .query_row(
            &format!(
                "SELECT ({})",
                HOUSEHOLD_TABLES
                    .iter()
                    .map(|table| format!("(SELECT COUNT(*) FROM \"{table}\")"))
                    .collect::<Vec<_>>()
                    .join(" + ")
            ),
            [],
            |row| row.get(0),
        )
        .map_err(map_sql_error)?;
    let copied: u64 = counts.values().sum();
    if total != copied as i64 {
        return Err(HouseholdError::new(
            "household_restore_conflict",
            "Destination household database was not empty; refusing to overwrite or merge records.",
        ));
    }
    Ok(counts)
}

/// Copy all household-owned tables and files from a source runtime into a new directory root.
pub fn copy_household_into_directory(
    source_store: &SqliteTaskStore,
    source_profile_id: &str,
    source_root: &Path,
    destination_root: &Path,
    destination_profile_id: &str,
) -> Result<BTreeMap<String, u64>, HouseholdError> {
    std::fs::create_dir_all(destination_root).map_err(|error| {
        HouseholdError::new("household_io_error", format!("create staging: {error}"))
    })?;
    let database = destination_root.join(HOUSEHOLD_DATABASE_FILE);
    let destination_store = SqliteTaskStore::open_for_profile(&database, destination_profile_id)
        .map_err(HouseholdError::from)?;
    let mut copy_result: Option<Result<BTreeMap<String, u64>, HouseholdError>> = None;
    let write_result = destination_store.database().write(|transaction| {
        source_store.database().read(|source| {
            copy_result = Some(copy_household_tables(
                source,
                transaction,
                destination_profile_id,
            ));
            Ok(())
        })
    });
    if let Err(error) = write_result {
        return Err(HouseholdError::from(error));
    }
    let counts = copy_result
        .ok_or_else(|| HouseholdError::new("household_io_error", "household copy did not run"))??;
    drop(destination_store);
    // Produce one standalone database file: checkpoint and leave rollback-journal mode so no
    // WAL/SHM sidecar is ever packaged or restored as an unlisted member. Opening the household
    // later re-enables WAL through the shared store.
    Connection::open(&database)
        .map_err(|error| {
            HouseholdError::new(
                "household_io_error",
                format!("open staged household database: {error}"),
            )
        })?
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode = DELETE;")
        .map_err(|error| {
            HouseholdError::new(
                "household_io_error",
                format!("finalize staged household database: {error}"),
            )
        })?;
    let source_residence = source_root.join(HOUSEHOLD_RESIDENCE_DIR);
    let destination_residence = destination_root.join(HOUSEHOLD_RESIDENCE_DIR);
    if source_residence.exists() {
        copy_tree_safe(&source_residence, &destination_residence)?;
    }
    let source_soul = source_root.join(HOUSEHOLD_SOUL_FILE);
    if source_soul.exists() {
        let metadata = std::fs::symlink_metadata(&source_soul).map_err(|error| {
            HouseholdError::new(
                "household_io_error",
                format!("inspect SOUL profiles: {error}"),
            )
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(HouseholdError::new(
                "household_unsafe_path",
                "The SOUL profile path is a symbolic link or not a regular file; refusing to copy it.",
            ));
        }
        std::fs::copy(&source_soul, destination_root.join(HOUSEHOLD_SOUL_FILE)).map_err(
            |error| {
                HouseholdError::new("household_io_error", format!("copy SOUL profiles: {error}"))
            },
        )?;
    }
    let _ = source_profile_id;
    Ok(counts)
}

fn copy_tree_safe(source: &Path, destination: &Path) -> Result<(), HouseholdError> {
    let metadata = std::fs::symlink_metadata(source).map_err(|error| {
        HouseholdError::new(
            "household_io_error",
            format!("inspect personal files: {error}"),
        )
    })?;
    if metadata.file_type().is_symlink() {
        return Err(HouseholdError::new(
            "household_unsafe_path",
            "A symbolic link was found in personal storage; refusing to copy it.",
        ));
    }
    if metadata.is_dir() {
        std::fs::create_dir_all(destination).map_err(|error| {
            HouseholdError::new(
                "household_io_error",
                format!("create personal directory: {error}"),
            )
        })?;
        for entry in std::fs::read_dir(source).map_err(|error| {
            HouseholdError::new(
                "household_io_error",
                format!("read personal directory: {error}"),
            )
        })? {
            let entry = entry.map_err(|error| {
                HouseholdError::new(
                    "household_io_error",
                    format!("read personal entry: {error}"),
                )
            })?;
            copy_tree_safe(&entry.path(), &destination.join(entry.file_name()))?;
        }
    } else if metadata.is_file() {
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                HouseholdError::new(
                    "household_io_error",
                    format!("create personal parent: {error}"),
                )
            })?;
        }
        std::fs::copy(source, destination).map_err(|error| {
            HouseholdError::new("household_io_error", format!("copy personal file: {error}"))
        })?;
    } else {
        return Err(HouseholdError::new(
            "household_unsafe_path",
            "An unsupported special file was found in personal storage; refusing to copy it.",
        ));
    }
    Ok(())
}

/// Move House Out: write a complete verified package to `destination` without deleting or changing
/// the source household. Refuses to overwrite an existing destination file.
pub fn export_package(
    runtime: &HouseholdRuntime,
    destination: &Path,
    snapshot_kind: Option<&str>,
    now: i64,
) -> Result<PackageVerification, HouseholdError> {
    if destination.exists() {
        return Err(HouseholdError::new(
            "household_package_exists",
            "The destination package already exists; refusing to overwrite it.",
        ));
    }
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|error| {
        HouseholdError::new(
            "household_io_error",
            format!("create package directory: {error}"),
        )
    })?;
    let staging = parent.join(format!(".rchh-export-{}", rc_core::random::random_hex(8)));
    std::fs::create_dir_all(staging.join("data")).map_err(|error| {
        HouseholdError::new(
            "household_io_error",
            format!("create export staging: {error}"),
        )
    })?;
    let result = (|| -> Result<PackageVerification, HouseholdError> {
        let data_root = staging.join("data");
        let counts = copy_household_into_directory(
            &runtime.store,
            &runtime.profile_id,
            &runtime.data_root,
            &data_root,
            &runtime.household_id,
        )?;
        let household_manifest_bytes =
            serde_json::to_vec_pretty(&runtime.manifest).map_err(|_| {
                HouseholdError::new(
                    "household_corrupt",
                    "Household manifest serialization failed.",
                )
            })?;
        std::fs::write(
            staging.join(HOUSEHOLD_MANIFEST_FILE),
            &household_manifest_bytes,
        )
        .map_err(|error| {
            HouseholdError::new("household_io_error", format!("write manifest: {error}"))
        })?;
        let (files, directories) = collect_package_files(&staging)?;
        let fingerprint = super::state_fingerprint(runtime)?;
        let manifest = PackageManifest {
            format: HOUSEHOLD_PACKAGE_FORMAT.to_string(),
            format_version: HOUSEHOLD_PACKAGE_VERSION,
            package_id: format!("pkg:{}", rc_core::random::random_hex(12)),
            created_at: now,
            household_id: runtime.household_id.clone(),
            display_name: runtime.manifest.display_name.clone(),
            household_created_at: runtime.manifest.created_at,
            household_format_version: runtime.manifest.format_version,
            source_session_schema_version: SESSION_SCHEMA_VERSION,
            contents: PackageContents {
                database: format!("data/{HOUSEHOLD_DATABASE_FILE}"),
                tables: counts,
                files: files.clone(),
                directories: directories.clone(),
            },
            excluded: HOUSEHOLD_EXCLUDED
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
            unsupported: HOUSEHOLD_UNSUPPORTED
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
            snapshot_kind: snapshot_kind.map(str::to_string),
            state_fingerprint: Some(fingerprint),
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|_| {
            HouseholdError::new(
                "household_corrupt",
                "Package manifest serialization failed.",
            )
        })?;
        let manifest_digest = sha256_hex(&manifest_bytes);
        let temp_package = parent.join(format!(
            ".{}.tmp-{}",
            destination
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| "household.rchh".to_string()),
            rc_core::random::random_hex(6)
        ));
        let write_result = write_package_zip(
            &temp_package,
            &manifest_bytes,
            manifest_digest.as_bytes(),
            &household_manifest_bytes,
            &files,
            &staging,
        );
        if let Err(error) = write_result {
            let _ = std::fs::remove_file(&temp_package);
            return Err(error);
        }
        if export_failure_injected() {
            let _ = std::fs::remove_file(&temp_package);
            return Err(HouseholdError::new(
                "household_export_interrupted",
                "simulated interrupted export for recovery testing",
            ));
        }
        let verification = match verify_package(&temp_package) {
            Ok(verification) => verification,
            Err(error) => {
                let _ = std::fs::remove_file(&temp_package);
                return Err(error);
            }
        };
        if verification.household_id != runtime.household_id {
            let _ = std::fs::remove_file(&temp_package);
            return Err(HouseholdError::new(
                "household_identity_conflict",
                "Exported package identity did not verify.",
            ));
        }
        if destination.exists() {
            let _ = std::fs::remove_file(&temp_package);
            return Err(HouseholdError::new(
                "household_package_exists",
                "The destination package appeared during export; refusing to overwrite it.",
            ));
        }
        std::fs::rename(&temp_package, destination).map_err(|error| {
            let _ = std::fs::remove_file(&temp_package);
            HouseholdError::new("household_io_error", format!("activate package: {error}"))
        })?;
        Ok(verification)
    })();
    let _ = std::fs::remove_dir_all(&staging);
    result
}

fn collect_package_files(
    staging: &Path,
) -> Result<(Vec<PackageFileEntry>, Vec<String>), HouseholdError> {
    let data_root = staging.join("data");
    let mut files = Vec::new();
    let mut directories = Vec::new();
    let mut stack = vec![data_root.clone()];
    while let Some(directory) = stack.pop() {
        let mut entries = std::fs::read_dir(&directory)
            .map_err(|error| {
                HouseholdError::new("household_io_error", format!("scan export: {error}"))
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| {
                HouseholdError::new("household_io_error", format!("scan export: {error}"))
            })?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
                HouseholdError::new(
                    "household_io_error",
                    format!("inspect export entry: {error}"),
                )
            })?;
            if metadata.file_type().is_symlink() {
                return Err(HouseholdError::new(
                    "household_unsafe_path",
                    "A symbolic link appeared in export staging; refusing to package it.",
                ));
            }
            let relative = path
                .strip_prefix(staging)
                .map_err(|_| {
                    HouseholdError::new("household_unsafe_path", "Export path escaped staging.")
                })?
                .to_string_lossy()
                .replace('\\', "/");
            if metadata.is_dir() {
                if relative.starts_with(&format!("data/{HOUSEHOLD_RESIDENCE_DIR}")) {
                    directories.push(format!("{relative}/"));
                }
                stack.push(path);
            } else if metadata.is_file() {
                let (size, sha256) = hash_file(&path)?;
                files.push(PackageFileEntry {
                    path: relative,
                    size,
                    sha256,
                });
            } else {
                return Err(HouseholdError::new(
                    "household_unsafe_path",
                    "A special file appeared in export staging; refusing to package it.",
                ));
            }
        }
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    directories.sort();
    Ok((files, directories))
}

fn write_package_zip(
    path: &Path,
    manifest_bytes: &[u8],
    manifest_digest: &[u8],
    household_manifest_bytes: &[u8],
    files: &[PackageFileEntry],
    staging: &Path,
) -> Result<(), HouseholdError> {
    let file = File::create(path).map_err(|error| {
        HouseholdError::new(
            "household_io_error",
            format!("create package file: {error}"),
        )
    })?;
    let mut writer = zip::ZipWriter::new(BufWriter::new(file));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(true);
    let zip_error = |error: zip::result::ZipError| {
        HouseholdError::new(
            "household_io_error",
            format!("package write failed: {error}"),
        )
    };
    writer
        .start_file("manifest.json", options)
        .map_err(zip_error)?;
    writer.write_all(manifest_bytes).map_err(|error| {
        HouseholdError::new(
            "household_io_error",
            format!("package write failed: {error}"),
        )
    })?;
    writer
        .start_file("manifest.sha256", options)
        .map_err(zip_error)?;
    writer.write_all(manifest_digest).map_err(|error| {
        HouseholdError::new(
            "household_io_error",
            format!("package write failed: {error}"),
        )
    })?;
    writer
        .start_file(HOUSEHOLD_MANIFEST_FILE, options)
        .map_err(zip_error)?;
    writer
        .write_all(household_manifest_bytes)
        .map_err(|error| {
            HouseholdError::new(
                "household_io_error",
                format!("package write failed: {error}"),
            )
        })?;
    for entry in files {
        writer
            .start_file(entry.path.clone(), options)
            .map_err(zip_error)?;
        let source = staging.join(&entry.path);
        let mut input = File::open(&source).map_err(|error| {
            HouseholdError::new("household_io_error", format!("read export file: {error}"))
        })?;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let read = input.read(&mut buffer).map_err(|error| {
                HouseholdError::new("household_io_error", format!("read export file: {error}"))
            })?;
            if read == 0 {
                break;
            }
            writer.write_all(&buffer[..read]).map_err(|error| {
                HouseholdError::new(
                    "household_io_error",
                    format!("package write failed: {error}"),
                )
            })?;
        }
    }
    let mut inner = writer.finish().map_err(zip_error)?;
    inner.flush().map_err(|error| {
        HouseholdError::new(
            "household_io_error",
            format!("package flush failed: {error}"),
        )
    })?;
    if let Ok(file) = inner.into_inner() {
        let _ = file.sync_all();
    }
    Ok(())
}

fn target_storage_conflicts(
    profile_dir: &Path,
    host_store: &SqliteTaskStore,
    target_storage: &Path,
) -> Result<(bool, Vec<String>), HouseholdError> {
    let mut conflicts = Vec::new();
    let config = super::HouseholdLocalConfig::load(profile_dir)?;
    if config.storage_path.is_some() {
        conflicts.push(
            "This profile already has an active household storage location. Move House In requires a clean profile or a new target.".to_string(),
        );
    }
    if profile_has_household_data(profile_dir, host_store)? {
        conflicts.push(
            "This profile already contains legacy household data (2E.9/2E.10 residents, mailboxes or personal files). Restoring would replace or merge identities; use a clean profile or a separate household location.".to_string(),
        );
    }
    if target_storage.exists() {
        if !target_storage.is_dir() {
            conflicts.push(
                "The target household storage path exists and is not a directory.".to_string(),
            );
        } else {
            let non_empty = std::fs::read_dir(target_storage)
                .map_err(|error| {
                    HouseholdError::new("household_unavailable", format!("inspect target: {error}"))
                })?
                .next()
                .is_some();
            if non_empty {
                conflicts.push(
                    "The target household storage directory already exists and is not empty; refusing to overwrite or replace it.".to_string(),
                );
            }
        }
    }
    Ok((conflicts.is_empty(), conflicts))
}

fn available_space_for(path: &Path) -> Option<u64> {
    let mut current = path;
    loop {
        if current.exists() {
            return rc_core::drive::free_space(current).map(|space| space.available);
        }
        current = current.parent()?;
    }
}

/// Preview restoring a package into a clean profile/household location without changing anything.
pub fn preview_restore(
    profile_dir: &Path,
    host_store: &SqliteTaskStore,
    package_path: &Path,
    target_storage: Option<&Path>,
) -> Result<RestorePreview, HouseholdError> {
    let verification = verify_package(package_path)?;
    let target = target_storage
        .map(Path::to_path_buf)
        .unwrap_or_else(|| profile_dir.join("household"));
    let (target_clean, mut conflicts) = target_storage_conflicts(profile_dir, host_store, &target)?;
    if let Some(available) = available_space_for(&target)
        && available
            < verification
                .extracted_bytes
                .saturating_add(MIN_RESTORE_MARGIN_BYTES)
    {
        conflicts.push(format!(
            "Insufficient free space at the target: need about {} bytes plus safety margin, have {} bytes.",
            verification.extracted_bytes, available
        ));
    }
    let requirements = vec![
        "Host models, providers and credentials are not included and are not required for restore. Configure them separately on this installation; resident identities, rooms, personal files and mailboxes are preserved without them.".to_string(),
        format!(
            "The household will be activated from portable storage at {}.",
            target.to_string_lossy()
        ),
    ];
    Ok(RestorePreview {
        can_restore: conflicts.is_empty(),
        target_clean,
        conflicts,
        requirements,
        target_profile: profile_dir.to_string_lossy().to_string(),
        target_storage: target.to_string_lossy().to_string(),
        verification,
    })
}

/// Move House In / restore: validate and stage the package, check compatibility and space, then
/// atomically activate a portable household in the clean target profile. The source package and
/// any original household are never modified or deleted.
pub fn restore_package(
    profile_dir: &Path,
    host_store: &SqliteTaskStore,
    package_path: &Path,
    options: RestoreOptions,
) -> Result<RestoreReceipt, HouseholdError> {
    if !options.confirm {
        return Err(HouseholdError::new(
            "household_confirmation_required",
            "Move House In changes the active household and requires explicit confirmation.",
        ));
    }
    let _ = recover_interrupted_migration(profile_dir)?;
    let verification = verify_package(package_path)?;
    let target = options
        .target_storage
        .clone()
        .unwrap_or_else(|| profile_dir.join("household"));
    let (clean, conflicts) = target_storage_conflicts(profile_dir, host_store, &target)?;
    if !clean {
        return Err(HouseholdError::new(
            "household_restore_conflict",
            conflicts.join(" "),
        ));
    }
    let available = options
        .available_bytes_override
        .or_else(|| available_space_for(&target));
    if let Some(available) = available
        && available
            < verification
                .extracted_bytes
                .saturating_add(MIN_RESTORE_MARGIN_BYTES)
    {
        return Err(HouseholdError::new(
            "household_insufficient_space",
            format!(
                "Not enough free space to restore: need about {} bytes plus a safety margin, available {} bytes. Existing data was preserved.",
                verification.extracted_bytes, available
            ),
        ));
    }
    let parent = target
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|error| {
        HouseholdError::new(
            "household_io_error",
            format!("create restore parent: {error}"),
        )
    })?;
    let stage_name = format!(".household.restore-{}", rc_core::random::random_hex(8));
    let stage = parent.join(stage_name);
    let marker = RestoreMarker {
        package_digest: verification.package_sha256.clone(),
        household_id: verification.household_id.clone(),
        target_storage: target.clone(),
        stage_path: stage.clone(),
        phase: "extracting".to_string(),
        created_at: options.now,
    };
    atomic_write_json(&restore_marker_path(profile_dir), &marker)?;
    let result = (|| -> Result<RestoreReceipt, HouseholdError> {
        std::fs::create_dir_all(&stage).map_err(|error| {
            HouseholdError::new(
                "household_io_error",
                format!("create restore staging: {error}"),
            )
        })?;
        extract_package_to_household(package_path, &stage, &verification)?;
        // Verify the staged household before activation.
        let staged_runtime = {
            let manifest = read_manifest(&stage)?;
            let store = SqliteTaskStore::open_for_profile(
                stage.join(HOUSEHOLD_DATABASE_FILE),
                &manifest.household_id,
            )
            .map_err(HouseholdError::from)?;
            verify_quick_check(&store)?;
            let counts = household_table_counts(&store)?;
            if !tables_compatible(&verification.tables, &counts) {
                return Err(HouseholdError::new(
                    "household_package_invalid",
                    "Staged household table counts do not match the verified package.",
                ));
            }
            store
                .database()
                .read(|connection| {
                    verify_household_tables(connection, &manifest.household_id).map_err(|error| {
                        crate::session_store::StorageError::Corrupt(error.message().to_string())
                    })
                })
                .map_err(HouseholdError::from)?;
            manifest
        };
        if target.exists() {
            let empty = std::fs::read_dir(&target)
                .map_err(|error| {
                    HouseholdError::new("household_unavailable", format!("inspect target: {error}"))
                })?
                .next()
                .is_none();
            if !empty {
                return Err(HouseholdError::new(
                    "household_restore_conflict",
                    "Target household storage became non-empty during restore; existing data was preserved.",
                ));
            }
            std::fs::remove_dir(&target).map_err(|error| {
                HouseholdError::new(
                    "household_io_error",
                    format!("prepare target directory: {error}"),
                )
            })?;
        }
        std::fs::rename(&stage, &target).map_err(|error| {
            HouseholdError::new(
                "household_io_error",
                format!("activate restored household: {error}"),
            )
        })?;
        let mut config = super::HouseholdLocalConfig::load(profile_dir)?;
        config.storage_path = Some(target.to_string_lossy().to_string());
        config.reset_snapshot_state();
        config.save(profile_dir)?;
        // Establish a verified recovery point immediately after activation; a failure here is
        // recorded visibly but does not undo a successful restore.
        let initial_snapshot_error =
            match HouseholdRuntime::open_portable(&target, false, options.now) {
                Ok(restored_runtime) => super::snapshot::create_snapshot(
                    &restored_runtime,
                    profile_dir,
                    super::snapshot::SnapshotKind::PreMigration,
                    options.now,
                )
                .err(),
                Err(error) => Some(error),
            };
        if let Some(error) = initial_snapshot_error {
            let mut current = super::HouseholdLocalConfig::load(profile_dir)?;
            current.last_snapshot_error = Some(format!("{}: {}", error.code(), error.message()));
            current.save(profile_dir)?;
        }
        let _ = std::fs::remove_file(restore_marker_path(profile_dir));
        Ok(RestoreReceipt {
            household_id: staged_runtime.household_id.clone(),
            display_name: staged_runtime.display_name.clone(),
            target_storage: target.to_string_lossy().to_string(),
            package_sha256: verification.package_sha256.clone(),
            restored_tables: verification.tables.clone(),
            restored_files: verification.files,
            restored_directories: verification.directories,
            restored_bytes: verification.extracted_bytes,
            source_package_untouched: true,
            previous_profile_preserved: true,
            activated: true,
            created_at: options.now,
        })
    })();
    if result.is_err() {
        if stage.exists() {
            let _ = std::fs::remove_dir_all(&stage);
        }
        // Keep a marker only if activation already renamed the stage; otherwise remove it.
        if !target.join(HOUSEHOLD_MANIFEST_FILE).is_file() {
            let _ = std::fs::remove_file(restore_marker_path(profile_dir));
        }
    }
    result
}

fn extract_package_to_household(
    package_path: &Path,
    stage: &Path,
    verification: &PackageVerification,
) -> Result<(), HouseholdError> {
    let file = File::open(package_path).map_err(|error| {
        HouseholdError::new(
            "household_package_invalid",
            format!("open package: {error}"),
        )
    })?;
    let mut archive = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|_| package_error("Household package is not a valid archive."))?;
    let mut manifest_bytes = None;
    let mut manifest_hash_bytes = None;
    let mut household_manifest_bytes = None;
    let mut entries: Vec<(String, usize, u64)> = Vec::new();
    for index in 0..archive.len() {
        let (name, size, symlink) = {
            let entry = archive
                .by_index_raw(index)
                .map_err(|_| package_error("Household package directory is corrupt."))?;
            (
                zip_entry_name(&entry)?,
                entry.size(),
                is_symlink_entry(&entry),
            )
        };
        validate_entry_name(&name)?;
        if symlink {
            return Err(unsafe_archive("Package contains a symbolic link entry."));
        }
        if name == "manifest.json" {
            manifest_bytes = Some(read_zip_member(&mut archive, index, MAX_JSON_CAPTURE)?);
        } else if name == "manifest.sha256" {
            manifest_hash_bytes = Some(read_zip_member(&mut archive, index, 256)?);
        } else if name == HOUSEHOLD_MANIFEST_FILE {
            household_manifest_bytes =
                Some(read_zip_member(&mut archive, index, MAX_JSON_CAPTURE)?);
        } else if !name.ends_with('/') {
            entries.push((name, index, size));
        }
    }
    let manifest_bytes =
        manifest_bytes.ok_or_else(|| package_error("Package manifest is missing."))?;
    let manifest_hash_bytes =
        manifest_hash_bytes.ok_or_else(|| package_error("Package manifest digest is missing."))?;
    if String::from_utf8_lossy(&manifest_hash_bytes).trim() != sha256_hex(&manifest_bytes) {
        return Err(package_error(
            "Package manifest integrity digest does not match during extraction.",
        ));
    }
    let manifest: PackageManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|_| package_error("Package manifest is invalid."))?;
    validate_manifest(&manifest)?;
    if manifest.household_id != verification.household_id {
        return Err(package_error("Package identity changed during extraction."));
    }
    let household_manifest_bytes = household_manifest_bytes
        .ok_or_else(|| package_error("Package household manifest is missing."))?;
    std::fs::write(
        stage.join(HOUSEHOLD_MANIFEST_FILE),
        &household_manifest_bytes,
    )
    .map_err(|error| {
        HouseholdError::new(
            "household_io_error",
            format!("write household manifest: {error}"),
        )
    })?;
    let by_path: BTreeMap<String, &PackageFileEntry> = manifest
        .contents
        .files
        .iter()
        .map(|entry| (entry.path.clone(), entry))
        .collect();
    if by_path.len() != entries.len() {
        return Err(package_error(
            "Package file list does not match archive entries.",
        ));
    }
    for (name, index, declared_size) in entries {
        let expected = by_path
            .get(&name)
            .ok_or_else(|| package_error("Undeclared package member during extraction."))?;
        if expected.size != declared_size {
            return Err(package_error(
                "Package member size mismatch during extraction.",
            ));
        }
        let destination_relative = if name == format!("data/{HOUSEHOLD_SOUL_FILE}") {
            PathBuf::from(HOUSEHOLD_SOUL_FILE)
        } else if let Some(rest) = name.strip_prefix("data/") {
            PathBuf::from(rest)
        } else {
            return Err(unsafe_archive("Unexpected package member path."));
        };
        if destination_relative
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return Err(unsafe_archive(
                "Unsafe package member path during extraction.",
            ));
        }
        let destination = stage.join(&destination_relative);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                HouseholdError::new(
                    "household_io_error",
                    format!("create extracted directory: {error}"),
                )
            })?;
        }
        let mut entry = archive
            .by_index(index)
            .map_err(|_| package_error("Package member could not be read."))?;
        if is_symlink_entry(&entry) {
            return Err(unsafe_archive("Package contains a symbolic link entry."));
        }
        let mut output = BufWriter::new(File::create(&destination).map_err(|error| {
            HouseholdError::new(
                "household_io_error",
                format!("create extracted file: {error}"),
            )
        })?);
        let mut hasher = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        let mut size = 0u64;
        loop {
            let read = entry
                .read(&mut buffer)
                .map_err(|_| package_error("Package member could not be decompressed."))?;
            if read == 0 {
                break;
            }
            size += read as u64;
            if size > expected.size {
                return Err(package_error(
                    "Package member grew beyond its declared size.",
                ));
            }
            hasher.update(&buffer[..read]);
            output.write_all(&buffer[..read]).map_err(|error| {
                HouseholdError::new(
                    "household_io_error",
                    format!("write extracted file: {error}"),
                )
            })?;
        }
        output.flush().map_err(|error| {
            HouseholdError::new(
                "household_io_error",
                format!("flush extracted file: {error}"),
            )
        })?;
        if size != expected.size || hex_digest(hasher.finalize()) != expected.sha256 {
            return Err(package_error(output_member_mismatch(&name)));
        }
    }
    for directory in &manifest.contents.directories {
        let Some(relative) = directory.strip_prefix("data/") else {
            return Err(unsafe_archive("Unsafe directory entry in package."));
        };
        let relative = relative.trim_end_matches('/');
        if Path::new(relative)
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return Err(unsafe_archive("Unsafe directory path during extraction."));
        }
        let destination = stage.join(relative);
        std::fs::create_dir_all(&destination).map_err(|error| {
            HouseholdError::new(
                "household_io_error",
                format!("create extracted directory: {error}"),
            )
        })?;
    }
    Ok(())
}

/// Helper used by tests to write a hostile archive with arbitrary names.
#[doc(hidden)]
pub fn test_only_write_hostile_archive(
    path: &Path,
    entries: &[(&str, &[u8])],
) -> Result<(), HouseholdError> {
    let file = File::create(path).map_err(|error| {
        HouseholdError::new(
            "household_io_error",
            format!("create test archive: {error}"),
        )
    })?;
    let mut writer = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, bytes) in entries {
        if name.ends_with('/') {
            writer
                .add_directory(name.trim_end_matches('/'), options)
                .map_err(|error| {
                    HouseholdError::new("household_io_error", format!("zip: {error}"))
                })?;
        } else {
            writer.start_file(*name, options).map_err(|error| {
                HouseholdError::new("household_io_error", format!("zip: {error}"))
            })?;
            writer.write_all(bytes).map_err(|error| {
                HouseholdError::new("household_io_error", format!("zip: {error}"))
            })?;
        }
    }
    writer
        .finish()
        .map_err(|error| HouseholdError::new("household_io_error", format!("zip: {error}")))?;
    Ok(())
}

/// Test helper: rewrite the package manifest inside an existing package, updating its digest,
/// without touching the data members. Used to test unsupported schema/format handling.
#[doc(hidden)]
pub fn test_only_rewrite_package_manifest(
    path: &Path,
    edit: impl FnOnce(&mut PackageManifest),
) -> Result<(), HouseholdError> {
    let file = File::open(path).map_err(|error| {
        HouseholdError::new("household_io_error", format!("open test package: {error}"))
    })?;
    let mut archive = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|_| package_error("test package is invalid"))?;
    let mut members: Vec<(String, Vec<u8>)> = Vec::new();
    for index in 0..archive.len() {
        let name = {
            let entry = archive
                .by_index_raw(index)
                .map_err(|_| package_error("test package directory is corrupt"))?;
            zip_entry_name(&entry)?
        };
        if name.ends_with('/') {
            continue;
        }
        let bytes = read_zip_member(&mut archive, index, MAX_ENTRY_BYTES)?;
        members.push((name, bytes));
    }
    drop(archive);
    let manifest_index = members
        .iter()
        .position(|(name, _)| name == "manifest.json")
        .ok_or_else(|| package_error("test package has no manifest"))?;
    let mut manifest: PackageManifest = serde_json::from_slice(&members[manifest_index].1)
        .map_err(|_| package_error("test package manifest is invalid"))?;
    edit(&mut manifest);
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|_| {
        HouseholdError::new("household_io_error", "test manifest serialization failed")
    })?;
    let digest = sha256_hex(&manifest_bytes).into_bytes();
    members[manifest_index].1 = manifest_bytes;
    if let Some(hash_entry) = members
        .iter_mut()
        .find(|(name, _)| name == "manifest.sha256")
    {
        hash_entry.1 = digest;
    } else {
        members.push(("manifest.sha256".to_string(), digest));
    }
    let temp = path.with_extension("rewrite-tmp");
    let out = File::create(&temp).map_err(|error| {
        HouseholdError::new(
            "household_io_error",
            format!("create test package: {error}"),
        )
    })?;
    let mut writer = zip::ZipWriter::new(BufWriter::new(out));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(true);
    for (name, bytes) in members {
        writer
            .start_file(name, options)
            .map_err(|error| HouseholdError::new("household_io_error", format!("zip: {error}")))?;
        writer
            .write_all(&bytes)
            .map_err(|error| HouseholdError::new("household_io_error", format!("zip: {error}")))?;
    }
    let mut inner = writer
        .finish()
        .map_err(|error| HouseholdError::new("household_io_error", format!("zip: {error}")))?;
    let _ = inner.flush();
    drop(inner);
    std::fs::rename(&temp, path).map_err(|error| {
        HouseholdError::new(
            "household_io_error",
            format!("replace test package: {error}"),
        )
    })?;
    Ok(())
}

/// Test helper: write an archive containing a symbolic-link member.
#[doc(hidden)]
pub fn test_only_write_symlink_archive(path: &Path) -> Result<(), HouseholdError> {
    let file = File::create(path).map_err(|error| {
        HouseholdError::new(
            "household_io_error",
            format!("create symlink test archive: {error}"),
        )
    })?;
    let mut writer = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    writer
        .add_symlink("data/token-house/residents/evil-link", "target", options)
        .map_err(|error| HouseholdError::new("household_io_error", format!("zip: {error}")))?;
    writer
        .finish()
        .map_err(|error| HouseholdError::new("household_io_error", format!("zip: {error}")))?;
    Ok(())
}

/// Write a legacy profile's household data to a verified package (pre-migration snapshot).
pub fn export_profile_pre_migration_snapshot(
    profile_dir: &Path,
    host_store: &SqliteTaskStore,
    destination: &Path,
    now: i64,
) -> Result<PackageVerification, HouseholdError> {
    let runtime = HouseholdRuntime::resolve_legacy(profile_dir, host_store.clone(), now)?;
    export_package(&runtime, destination, Some("pre-migration"), now)
}
