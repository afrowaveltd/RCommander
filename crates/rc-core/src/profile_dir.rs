//! Profile directories and an isolated temporary profile for tests.
//!
//! RCommander keeps every per-user store (settings, audit trail, sessions, chat recovery,
//! model catalogue, credential references, quota ledger, plugin state, Setup Guide progress
//! and temporary downloads) inside one *profile directory*. A test must never read or write
//! the real user profile: a constructor meant for tests creates a [`TemporaryProfile`]
//! **before** any component resolves a path, and the model/app keeps the guard alive for its
//! whole lifetime. Nothing depends on every test author remembering to redirect every store.
//!
//! The guard is explicit injection rather than a process-wide environment variable, so tests
//! running in parallel cannot interfere with each other's profiles.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// An owned, unique directory that is removed when dropped.
#[derive(Debug)]
pub struct TemporaryProfile {
    root: PathBuf,
}

impl TemporaryProfile {
    /// Create a unique empty profile directory under the operating system's temp directory.
    pub fn new() -> Self {
        Self::under(&std::env::temp_dir())
    }

    /// Create a unique empty profile directory under an explicit parent.
    pub fn under(parent: &Path) -> Self {
        for _ in 0..1000u32 {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos() as u64)
                .unwrap_or(0);
            let candidate = parent.join(format!(
                "rcommander-test-profile-{}-{id}-{nonce:016x}",
                std::process::id()
            ));
            if std::fs::create_dir_all(&candidate).is_ok() {
                return Self { root: candidate };
            }
        }
        // The OS temp directory refuses new directories: fail loudly through a path that
        // cannot be used silently. Tests construct this guard before asserting anything.
        panic!("could not create a temporary RCommander test profile under {parent:?}");
    }

    /// Root directory of the profile.
    pub fn path(&self) -> &Path {
        &self.root
    }

    /// A file inside the profile.
    pub fn file(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }
}

impl Default for TemporaryProfile {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for TemporaryProfile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_profiles_are_unique_directories_removed_on_drop() {
        let first = TemporaryProfile::new();
        let second = TemporaryProfile::new();
        assert_ne!(first.path(), second.path());
        assert!(first.path().is_dir());
        let path = first.path().to_path_buf();
        std::fs::write(first.file("settings.toml"), "language = \"en\"").unwrap();
        drop(first);
        assert!(!path.exists());
        assert!(second.path().is_dir());
    }

    #[test]
    fn a_profile_under_an_explicit_parent_stays_inside_it() {
        let parent = tempfile::tempdir().unwrap();
        let profile = TemporaryProfile::under(parent.path());
        assert!(profile.path().starts_with(parent.path()));
        assert!(profile.file("audit.log").starts_with(parent.path()));
    }
}
