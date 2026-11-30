//! Bounded original-file text reads for explicit agent analysis.
use crate::policy::{Decision, Policy, Request};
use std::fs::{File, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};

pub const MAX_TEXT_BYTES: usize = 8192;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_original_is_read_without_copy_and_with_a_strict_byte_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.txt");
        let content = "a".repeat(MAX_TEXT_BYTES + 32);
        std::fs::write(&path, &content).unwrap();
        let policy = Policy::for_user_profile(None);
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        let result = target.read(&policy, 0).unwrap();
        assert_eq!(result.text.len(), MAX_TEXT_BYTES);
        assert!(result.truncated);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn changed_files_and_revoked_access_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.txt");
        std::fs::write(&path, "original").unwrap();
        let policy = Policy::for_user_profile(None);
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        assert!(target.read(&Policy::restrictive(), 0).is_err());
        std::fs::write(&path, "different content").unwrap();
        assert!(target.read(&policy, 0).is_err());
    }

    #[test]
    fn sensitive_names_and_binary_data_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let policy = Policy::for_user_profile(None);
        for name in ["credentials.json", ".env", "private-key.txt"] {
            let path = dir.path().join(name);
            std::fs::write(&path, "test").unwrap();
            assert!(TextTarget::capture(&path, &policy, 0).is_err());
        }
        let path = dir.path().join("binary.txt");
        std::fs::write(&path, b"abc\0def").unwrap();
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        assert!(target.read(&policy, 0).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn replacing_a_selected_file_with_a_symlink_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.txt");
        let other = dir.path().join("other.txt");
        std::fs::write(&path, "original").unwrap();
        std::fs::write(&other, "not authorized").unwrap();
        let policy = Policy::for_user_profile(None);
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&other, &path).unwrap();
        assert!(target.read(&policy, 0).is_err());
        assert!(TextTarget::capture(&path, &policy, 0).is_err());
    }
}
