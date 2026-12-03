//! The application's copy store: where a reviewed replacement keeps what it destroyed.
//!
//! A reviewed replacement normally keeps its copy beside the original, because that is
//! where the owner will look for it. When that is impossible — the folder refuses a new
//! entry, a policy denies creating there, or the volume has no room — the copy goes into
//! an explicitly authorized location inside the application profile instead, so the
//! replacement can still be honest about preserving the original.
//!
//! The index is not a second file-operation framework. The copy is published by the same
//! guarded staged placement a reviewed document uses, the record is the same
//! [`FileRecord`] the edit workspace already writes, and the manifest uses the existing
//! serializer. [`crate::transaction::Transaction`] is deliberately not used for the copy
//! itself: it is built around changing a target file, and this step changes nothing — it
//! only preserves bytes the caller is about to destroy.

use crate::artifacts::{self, CollisionChoice};
use crate::error::{CoreError, CoreResult};
use crate::staged_output::Directory;
use crate::transaction::{FileRecord, Manifest};
use std::path::{Component, Path, PathBuf};

/// Directory name inside the profile.
pub const STORE_DIRECTORY: &str = "backups";

/// Everything a retained copy must record about what it preserves.
#[derive(Clone, Copy, Debug)]
pub struct CopyRecord<'a> {
    /// The file whose previous bytes are being preserved.
    pub original: &'a Path,
    /// Where the copy is, or will be, written.
    pub copy: &'a Path,
    /// The exact bytes the copy must hold.
    pub bytes: &'a [u8],
    /// What the original looked like when it was reviewed.
    pub snapshot: &'a crate::artifacts::OriginalSnapshot,
    /// The operation that destroyed the content, in the owner's words.
    pub operation: &'a str,
    /// When the record is written, Unix seconds.
    pub now: i64,
}

/// An empty directory reserved for one copy, with its pinned guard.
#[derive(Clone, Debug)]
pub struct Reservation {
    /// The pinned, empty, private directory.
    pub directory: std::sync::Arc<Directory>,
    /// The plain name the copy will occupy inside it.
    pub name: String,
    directory_path: PathBuf,
}

impl Reservation {
    /// Where the copy belongs.
    pub fn copy(&self) -> PathBuf {
        let target = self.directory.path().join(&self.name);
        if target.exists() || !self.directory_path.exists() {
            target
        } else {
            self.directory_path.join(&self.name)
        }
    }
}

/// One retained copy plus the directory that holds it and its manifest.
#[derive(Clone, Debug)]
pub struct RetainedCopy {
    /// The transaction directory holding the copy and its manifest.
    pub directory: PathBuf,
    /// What the transaction recorded, including the operation and the fingerprints.
    pub record: FileRecord,
}

impl RetainedCopy {
    /// The bytes that preserve the destroyed content, when the copy is still readable.
    pub fn contents(&self) -> CoreResult<Vec<u8>> {
        let path = self
            .record
            .backup
            .as_ref()
            .ok_or_else(|| CoreError::Invalid("backups.no_copy".into()))?;
        std::fs::read(path).map_err(|error| CoreError::io(path, error))
    }

    /// True when the copy still matches the fingerprint recorded when it was taken.
    ///
    /// A record whose copy no longer verifies is not evidence: it is reported instead of
    /// being offered as a restore.
    pub fn verify(&self) -> bool {
        let Some(expected) = self
            .record
            .original_hash
            .as_ref()
            .or(self.record.backup_hash.as_ref())
        else {
            return false;
        };
        self.record
            .backup
            .as_ref()
            .and_then(|path| std::fs::read(path).ok())
            .is_some_and(|bytes| {
                &crate::checksum::hash_bytes(&bytes, crate::checksum::Algorithm::Sha256) == expected
            })
    }

    /// When the copy was taken, Unix seconds.
    pub fn recorded(&self) -> i64 {
        self.record.recorded.unwrap_or_default()
    }
}

/// An explicitly authorized location inside the profile for copies that cannot sit beside
/// their original.
#[derive(Clone, Debug)]
pub struct BackupStore {
    directory: PathBuf,
}

impl BackupStore {
    /// The store inside an application profile directory.
    pub fn in_profile(config_directory: &Path) -> Self {
        Self {
            directory: config_directory.join(STORE_DIRECTORY),
        }
    }

    /// Use an exact directory, which the caller has already authorized.
    pub fn at(directory: PathBuf) -> Self {
        Self { directory }
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Take a verified copy of `bytes` and record why it exists.
    ///
    /// `authorize` is asked about the exact copy path *before* anything is written there:
    /// creating a backup is a filesystem creation of its own, and it is not implied by the
    /// permission to replace the original. A refusal leaves the store unchanged.
    ///
    /// The copy is published by the guarded staged placement with no-replace semantics, so
    /// a partial file can never appear under a name that looks like a valid backup.
    pub fn keep(
        &self,
        copy: CopyRecord<'_>,
        authorize: impl FnMut(&Path) -> CoreResult<()>,
    ) -> CoreResult<RetainedCopy> {
        let reservation = self.reserve(copy.now, copy.original, authorize)?;
        let placed = artifacts::create_in(
            &reservation.directory,
            &reservation.name,
            copy.bytes,
            &CollisionChoice::Skip,
            |_| Ok(()),
        )?;
        // The record must point at where the copy actually is, not at what the caller
        // wanted it to be.
        self.finish(
            &reservation,
            CopyRecord {
                copy: &placed,
                ..copy
            },
        )
    }

    /// Reserve an empty, pinned directory for one copy, and authorize its exact path.
    ///
    /// Nothing is written before the authorization succeeds, so a denied destination
    /// changes nothing at all.
    pub fn reserve(
        &self,
        now: i64,
        original: &Path,
        mut authorize: impl FnMut(&Path) -> CoreResult<()>,
    ) -> CoreResult<Reservation> {
        let directory_path = self.free_directory(now, original)?;
        let name = original
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "original".to_string());
        authorize(&directory_path.join(&name))?;
        create_private_directory(&directory_path)?;
        let guarded = Directory::open(&directory_path)
            .map_err(|error| CoreError::io(&directory_path, error))?;
        Ok(Reservation {
            directory: std::sync::Arc::new(guarded),
            name,
            directory_path,
        })
    }

    /// Record a copy that has already been placed elsewhere, and prove it while doing so.
    ///
    /// This is how a copy kept *beside* the original still appears in the index: the copy
    /// exists where the owner will look for it, and the record here is what makes it
    /// findable and verifiable later.
    pub fn record(&self, copy: CopyRecord<'_>) -> CoreResult<RetainedCopy> {
        let directory_path = self.free_directory(copy.now, copy.original)?;
        self.write_record(&directory_path, copy)
    }

    /// Record and verify the copy that belongs to `reservation`.
    pub fn finish(
        &self,
        reservation: &Reservation,
        copy: CopyRecord<'_>,
    ) -> CoreResult<RetainedCopy> {
        self.write_record(&reservation.directory_path, copy)
    }

    fn write_record(&self, directory: &Path, copy: CopyRecord<'_>) -> CoreResult<RetainedCopy> {
        let stored = std::fs::read(copy.copy).map_err(|error| CoreError::io(copy.copy, error))?;
        if stored != copy.bytes {
            return Err(CoreError::Invalid(format!(
                "{}: backups.copy_mismatch",
                copy.copy.display()
            )));
        }
        let digest = crate::checksum::hash_bytes(copy.bytes, crate::checksum::Algorithm::Sha256);
        let record = FileRecord {
            target: copy.original.to_path_buf(),
            original_hash: Some(digest.clone()),
            new_hash: digest.clone(),
            backup: Some(copy.copy.to_path_buf()),
            created: false,
            original_identity: copy.snapshot.identity(),
            original_size: Some(copy.bytes.len() as u64),
            original_modified: copy.snapshot.modified(),
            original_mode: copy.snapshot.mode(),
            backup_hash: Some(digest),
            recorded: Some(copy.now),
            operation: Some(copy.operation.to_string()),
        };
        let manifest = Manifest {
            files: vec![record.clone()],
            finished: Some(copy.now),
            label: copy.operation.to_string(),
        };
        std::fs::create_dir_all(directory).map_err(|error| CoreError::io(directory, error))?;
        create_private_directory(directory)?;
        let path = directory.join("manifest.toml");
        std::fs::write(&path, manifest.to_text()).map_err(|error| CoreError::io(&path, error))?;
        Ok(RetainedCopy {
            directory: directory.to_path_buf(),
            record,
        })
    }

    /// A transaction directory that does not exist yet.
    ///
    /// A name is never reused: an existing directory means an existing record, and
    /// overwriting a record is how evidence disappears.
    fn free_directory(&self, now: i64, original: &Path) -> CoreResult<PathBuf> {
        std::fs::create_dir_all(&self.directory)
            .map_err(|error| CoreError::io(&self.directory, error))?;
        let stem = original
            .file_name()
            .map(|name| safe_component(&name.to_string_lossy()))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "original".to_string());
        for attempt in 0..1000u32 {
            let name = format!("{now:010}-{attempt:03}-{stem}");
            let candidate = self.directory.join(name);
            if !artifacts::is_occupied(&candidate) {
                return Ok(candidate);
            }
        }
        Err(CoreError::Invalid(format!(
            "{}: backups.no_free_slot",
            self.directory.display()
        )))
    }

    /// Every readable record, newest first.
    pub fn entries(&self) -> Vec<RetainedCopy> {
        let Ok(read) = std::fs::read_dir(&self.directory) else {
            return Vec::new();
        };
        let mut entries: Vec<RetainedCopy> = read
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .flat_map(|entry| {
                let directory = entry.path();
                let manifest = Manifest::load(&directory.join("manifest.toml"));
                manifest.files.into_iter().map(move |record| RetainedCopy {
                    directory: directory.clone(),
                    record,
                })
            })
            .collect();
        entries.sort_by(|left, right| {
            right
                .recorded()
                .cmp(&left.recorded())
                .then_with(|| right.record.target.cmp(&left.record.target))
        });
        entries
    }

    /// The newest record for one original path.
    pub fn latest_for(&self, original: &Path) -> Option<RetainedCopy> {
        self.entries()
            .into_iter()
            .find(|entry| entry.record.target == original)
    }
}

/// Create the store's own directory so the guarded placement will accept it.
///
/// The guard refuses a folder that its group or other users may write in, which is the
/// right rule for a copy of a private document. A directory created under a permissive
/// umask would fail that rule, so the mode is set explicitly rather than inherited.
fn create_private_directory(path: &Path) -> CoreResult<()> {
    std::fs::create_dir_all(path).map_err(|error| CoreError::io(path, error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| CoreError::io(path, error))?;
    }
    Ok(())
}

/// A single path component with anything a filesystem may refuse replaced.
fn safe_component(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(['.', '_']).to_string();
    trimmed.chars().take(64).collect()
}

/// True when `name` is a bare file name that stays inside its directory.
pub fn is_plain_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(_)), None)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A copy record whose bytes are their own snapshot, which is what a caller that has
    /// already fingerprinted the original supplies.
    fn record<'a>(
        original: &'a Path,
        bytes: &'a [u8],
        operation: &'a str,
        now: i64,
    ) -> CopyRecord<'a> {
        CopyRecord {
            original,
            copy: original,
            bytes,
            snapshot: Box::leak(Box::new(crate::artifacts::OriginalSnapshot::of_bytes(
                bytes,
            ))),
            operation,
            now,
        }
    }

    fn store() -> (tempfile::TempDir, BackupStore) {
        let profile = tempfile::tempdir().unwrap();
        let store = BackupStore::in_profile(profile.path());
        (profile, store)
    }

    #[test]
    fn a_copy_is_verified_and_linked_to_what_it_preserves() {
        let (profile, store) = store();
        let original = profile.path().join("Context.md");
        std::fs::write(&original, b"the reviewed body").unwrap();
        let kept = store
            .keep(
                record(
                    &original,
                    b"the reviewed body",
                    "replaced by a new document",
                    1_796_000_100,
                ),
                |_| Ok(()),
            )
            .unwrap();
        assert_eq!(kept.record.target, original);
        // A snapshot made from bytes alone carries no platform identity.
        assert_eq!(kept.record.original_identity, None);
        assert_eq!(kept.record.original_mode, None);
        assert_eq!(kept.record.original_modified, None);
        assert_eq!(
            kept.record.operation.as_deref(),
            Some("replaced by a new document")
        );
        assert_eq!(kept.record.recorded, Some(1_796_000_100));
        assert_eq!(kept.record.original_size, Some(17));
        assert!(kept.record.original_hash.is_some());
        assert_eq!(kept.record.backup_hash, kept.record.original_hash);
        assert_eq!(kept.contents().unwrap(), b"the reviewed body");
        assert!(kept.verify());
        // The transaction never touched the original.
        assert_eq!(std::fs::read(&original).unwrap(), b"the reviewed body");
    }

    #[test]
    fn two_copies_in_the_same_second_do_not_share_a_directory() {
        let (profile, store) = store();
        let original = profile.path().join("a.md");
        let first = store
            .keep(record(&original, b"one", "op", 1_796_000_000), |_| Ok(()))
            .unwrap();
        let second = store
            .keep(record(&original, b"two", "op", 1_796_000_000), |_| Ok(()))
            .unwrap();
        assert_ne!(first.directory, second.directory);
        assert_eq!(store.entries().len(), 2);
        assert_eq!(first.contents().unwrap(), b"one");
        assert_eq!(second.contents().unwrap(), b"two");
    }

    #[test]
    fn a_tampered_copy_is_not_offered_as_evidence() {
        let (profile, store) = store();
        let original = profile.path().join("b.md");
        let kept = store
            .keep(record(&original, b"genuine", "op", 1_796_000_000), |_| {
                Ok(())
            })
            .unwrap();
        assert!(kept.verify());
        let copy = kept.record.backup.clone().unwrap();
        std::fs::write(&copy, b"tampered").unwrap();
        assert!(!kept.verify());
    }

    #[test]
    fn the_newest_record_for_an_original_is_the_one_found() {
        let (profile, store) = store();
        let original = profile.path().join("c.md");
        let older = store
            .keep(record(&original, b"older", "op", 1_796_000_000), |_| Ok(()))
            .unwrap();
        let newer = store
            .keep(record(&original, b"newer", "op", 1_796_000_500), |_| Ok(()))
            .unwrap();
        let latest = store.latest_for(&original).unwrap();
        assert_eq!(latest.directory, newer.directory);
        assert_ne!(latest.directory, older.directory);
        assert_eq!(store.entries()[0].contents().unwrap(), b"newer");
    }

    #[test]
    fn a_refused_copy_destination_writes_nothing() {
        let (profile, store) = store();
        let original = profile.path().join("d.md");
        std::fs::write(&original, b"kept").unwrap();
        let error = store
            .keep(record(&original, b"kept", "op", 1_796_000_000), |_| {
                Err(CoreError::Invalid("backups.refused".into()))
            })
            .unwrap_err();
        assert!(error.to_string().contains("backups.refused"), "{error}");
        // No copy, no manifest, and the original untouched.
        assert!(store.entries().is_empty());
        let store_root = store.directory();
        let leftovers = std::fs::read_dir(store_root)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                    .count()
            })
            .unwrap_or(0);
        assert_eq!(leftovers, 0, "a refusal must not leave a directory behind");
        assert_eq!(std::fs::read(&original).unwrap(), b"kept");
    }

    #[test]
    fn an_unwritable_store_reports_rather_than_losing_the_original() {
        let profile = tempfile::tempdir().unwrap();
        // The store's parent is a file, so no directory can be created under it.
        let blocker = profile.path().join("blocked");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let store = BackupStore::at(blocker.join("backups"));
        let original = profile.path().join("e.md");
        std::fs::write(&original, b"kept").unwrap();
        assert!(
            store
                .keep(record(&original, b"kept", "op", 1), |_| Ok(()))
                .is_err()
        );
        assert_eq!(std::fs::read(&original).unwrap(), b"kept");
    }

    #[test]
    fn an_empty_store_offers_nothing_and_that_is_not_an_error() {
        let (profile, _store) = store();
        let missing = BackupStore::in_profile(profile.path());
        assert!(missing.entries().is_empty());
        assert!(missing.latest_for(Path::new("/nowhere")).is_none());
    }

    #[test]
    fn a_name_with_separators_never_becomes_a_directory_component() {
        assert!(is_plain_name("Context.md"));
        assert!(!is_plain_name("../escape.md"));
        assert!(!is_plain_name("sub/escape.md"));
        assert_eq!(safe_component("../a b:c"), "a_b_c");
        assert!(safe_component("").is_empty());
    }
}
