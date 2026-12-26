//! Validated atomic file replacement shared by small configuration stores.
//!
//! The previous pattern used by several stores was: write a temp file, try rename, and on
//! failure delete the destination and retry. That fallback can destroy the last valid
//! configuration when the second rename also fails (for example on Windows while another
//! handle is open). This module never deletes the destination before a replacement has
//! succeeded: it validates the serialized bytes, writes and syncs a unique temporary file
//! in the same directory, then attempts an atomic replace. On Windows, if the direct
//! replace fails, it moves the destination to a backup and restores it if the replacement
//! fails; the backup is kept for recovery if even restoration cannot complete.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum AtomicWriteError {
    Validation(String),
    Io(io::Error),
    /// Replacement failed after the original was moved aside, and restoring it failed.
    /// The backup path still holds the last valid contents.
    RecoveryRequired {
        backup: PathBuf,
        error: String,
    },
}

impl std::fmt::Display for AtomicWriteError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Validation(reason) => write!(formatter, "validation failed: {reason}"),
            Self::Io(error) => write!(formatter, "{error}"),
            Self::RecoveryRequired { backup, error } => write!(
                formatter,
                "replacement failed ({error}); last valid copy is preserved at {}",
                backup.display()
            ),
        }
    }
}

impl std::error::Error for AtomicWriteError {}

impl From<io::Error> for AtomicWriteError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Validate `bytes`, write them to a unique temp file in the destination directory, flush
/// and re-read the temp file, then atomically replace `path`. The original file is never
/// removed unless a completed replacement is being installed.
pub fn write_validated_atomic<F>(
    path: &Path,
    bytes: &[u8],
    validate: F,
) -> Result<(), AtomicWriteError>
where
    F: FnOnce(&[u8]) -> Result<(), String>,
{
    validate(bytes).map_err(AtomicWriteError::Validation)?;
    write_atomic_impl(path, bytes, &mut |temp, target| {
        std::fs::rename(temp, target)
    })
}

fn unique_sibling(path: &Path, extension: &str) -> PathBuf {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "store".into());
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!(
        ".{name}.{}.{}.{}",
        std::process::id(),
        counter,
        extension
    ))
}

fn write_atomic_impl(
    path: &Path,
    bytes: &[u8],
    rename: &mut dyn FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<(), AtomicWriteError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let temporary = unique_sibling(path, "tmp");
    let write_result = (|| -> io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temporary);
        return Err(AtomicWriteError::Io(error));
    }
    // Read back the bytes from disk so a short/partial write never replaces valid data.
    let round_trip = std::fs::read(&temporary);
    match round_trip {
        Ok(stored) if stored == bytes => {}
        Ok(_) => {
            let _ = std::fs::remove_file(&temporary);
            return Err(AtomicWriteError::Validation(
                "temporary file read-back differed".into(),
            ));
        }
        Err(error) => {
            let _ = std::fs::remove_file(&temporary);
            return Err(AtomicWriteError::Io(error));
        }
    }
    let result = replace_with_recovery(&temporary, path, rename);
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result?;
    crate::staged_output::sync_directory(parent);
    Ok(())
}

fn replace_with_recovery(
    temporary: &Path,
    target: &Path,
    rename: &mut dyn FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<(), AtomicWriteError> {
    match rename(temporary, target) {
        Ok(()) => Ok(()),
        Err(first) => {
            if !target.exists() {
                return Err(AtomicWriteError::Io(first));
            }
            // Never delete the original. Move it aside only if a backup name can be
            // created, then restore it if installing the new file fails.
            let backup = unique_sibling(target, "bak");
            if let Err(error) = rename(target, &backup) {
                return Err(AtomicWriteError::Io(first));
            }
            match rename(temporary, target) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&backup);
                    Ok(())
                }
                Err(error) => {
                    let restore = rename(&backup, target);
                    if restore.is_ok() {
                        Err(AtomicWriteError::Io(error))
                    } else {
                        Err(AtomicWriteError::RecoveryRequired {
                            backup,
                            error: error.to_string(),
                        })
                    }
                }
            }
        }
    }
}

/// Acquire a small cross-process lock file for a store's read-modify-write sequence.
/// The lock is released on drop. A stale lock older than `stale_after` is removed only
/// after its age is unambiguous; otherwise callers get an understandable timeout error.
pub struct StoreLock {
    path: PathBuf,
}

impl StoreLock {
    pub fn acquire(store_path: &Path) -> io::Result<Self> {
        let parent = store_path.parent().unwrap_or_else(|| Path::new("."));
        let name = store_path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "store".into());
        let lock = parent.join(format!(".{name}.lock"));
        if let Some(parent) = store_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        for attempt in 0..400u32 {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock)
            {
                Ok(mut file) => {
                    let _ = write!(file, "{}", std::process::id());
                    let _ = file.sync_all();
                    return Ok(Self { path: lock });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    // Only remove a lock that is clearly stale (crashed process), not one
                    // that is merely being held during a normal write.
                    if let Ok(metadata) = std::fs::metadata(&lock)
                        && let Ok(modified) = metadata.modified()
                        && modified.elapsed().is_ok_and(|age| age.as_secs() > 30)
                    {
                        let _ = std::fs::remove_file(&lock);
                        continue;
                    }
                    if attempt < 399 {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "configuration store is busy in another process",
        ))
    }
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Read a file and return `None` only when it genuinely does not exist. A present but
/// unreadable/corrupt file is an error, never silently reset to defaults.
pub fn read_existing(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn valid(_bytes: &[u8]) -> Result<(), String> {
        Ok(())
    }

    #[test]
    fn validation_failure_preserves_original_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.json");
        std::fs::write(&path, b"original").unwrap();
        let error = write_validated_atomic(&path, b"new", |_| Err("bad json".into())).unwrap_err();
        assert!(matches!(error, AtomicWriteError::Validation(_)));
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn successful_replace_is_readable_and_cleans_temporary_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.json");
        std::fs::write(&path, b"old").unwrap();
        write_validated_atomic(&path, b"new", valid).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(leftovers, vec!["store.json"]);
    }

    #[test]
    fn first_rename_failure_keeps_original_and_cleans_temp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.json");
        std::fs::write(&path, b"old").unwrap();
        let mut calls = 0;
        let result = write_atomic_impl(&path, b"new", &mut |_from, _to| {
            calls += 1;
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "busy"))
        });
        assert!(matches!(result, Err(AtomicWriteError::Io(_))));
        assert_eq!(
            calls, 2,
            "direct replace and backup move both fail without deleting original"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(leftovers, vec!["store.json"]);
    }

    #[test]
    fn backup_move_failure_leaves_original_and_temp_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.json");
        std::fs::write(&path, b"old").unwrap();
        let mut calls = 0;
        let result = write_atomic_impl(&path, b"new", &mut |_from, _to| {
            calls += 1;
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "locked"))
        });
        assert!(result.is_err());
        assert_eq!(calls, 2, "direct replace then backup move both fail closed");
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn second_rename_failure_restores_the_original_from_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.json");
        std::fs::write(&path, b"old").unwrap();
        let state = RefCell::new(Vec::<String>::new());
        let mut calls = 0;
        let result = write_atomic_impl(&path, b"new", &mut |from, to| {
            calls += 1;
            state
                .borrow_mut()
                .push(format!("{} -> {}", from.display(), to.display()));
            match calls {
                1 => Err(io::Error::new(io::ErrorKind::PermissionDenied, "direct")),
                2 => std::fs::rename(from, to), // move original to backup
                3 => Err(io::Error::new(io::ErrorKind::PermissionDenied, "install")),
                4 => std::fs::rename(from, to), // restore backup
                _ => Ok(()),
            }
        });
        assert!(matches!(result, Err(AtomicWriteError::Io(_))));
        assert_eq!(calls, 4);
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["store.json"]);
    }

    #[test]
    fn restore_failure_leaves_recovery_backup_and_reports_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.json");
        std::fs::write(&path, b"old").unwrap();
        let mut calls = 0;
        let result = write_atomic_impl(&path, b"new", &mut |from, to| {
            calls += 1;
            match calls {
                1 => Err(io::Error::new(io::ErrorKind::PermissionDenied, "direct")),
                2 => std::fs::rename(from, to), // original -> backup
                3 => Err(io::Error::new(io::ErrorKind::PermissionDenied, "install")),
                _ => Err(io::Error::new(io::ErrorKind::PermissionDenied, "restore")),
            }
        });
        match result {
            Err(AtomicWriteError::RecoveryRequired { backup, .. }) => {
                assert_eq!(std::fs::read(&backup).unwrap(), b"old");
                assert!(!path.exists());
            }
            other => panic!("expected recovery-required error, got {other:?}"),
        }
        // Temporary new file was cleaned up; the backup is the only copy left.
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        assert!(names.iter().any(|name| name.ends_with(".bak")), "{names:?}");
        assert!(
            !names.iter().any(|name| name.ends_with(".tmp")),
            "{names:?}"
        );
    }

    #[test]
    fn corrupt_existing_store_is_reported_not_treated_as_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.json");
        std::fs::write(&path, b"{not json").unwrap();
        let bytes = read_existing(&path).unwrap().unwrap();
        let parsed = serde_json::from_slice::<serde_json::Value>(&bytes);
        assert!(parsed.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{not json");
    }
}
