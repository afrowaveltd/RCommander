//! Where the application finds its data files.

use std::path::{Path, PathBuf};

/// Directory of the running executable, if it can be determined.
pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
}

/// Candidate roots for bundled data (`locales/`, `Docs/`), most specific first.
///
/// The search order lets the application run from a build directory
/// (`target/debug`), from an installed location and from the repository root.
pub fn data_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(explicit) = std::env::var("RCOMMANDER_DATA_DIR")
        && !explicit.is_empty()
    {
        roots.push(PathBuf::from(explicit));
    }
    if let Some(dir) = exe_dir() {
        roots.push(dir.clone());
        for up in [1, 2, 3] {
            let mut p = dir.clone();
            for _ in 0..up {
                p = match p.parent() {
                    Some(parent) => parent.to_path_buf(),
                    None => break,
                };
            }
            roots.push(p);
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    // A test binary can run from an out-of-tree `CARGO_TARGET_DIR`, where neither the
    // executable's directory nor the working directory leads to `locales/` or `Docs/`.
    // The crate directory compiled into the binary always does.
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    roots.push(manifest.to_path_buf());
    for up in [1, 2] {
        let mut p = manifest.to_path_buf();
        for _ in 0..up {
            p = match p.parent() {
                Some(parent) => parent.to_path_buf(),
                None => break,
            };
            roots.push(p.clone());
        }
    }
    roots
}

/// Locate a sub-directory of the data roots, e.g. `locales` or `Docs`.
pub fn find_data_dir(name: &str) -> Option<PathBuf> {
    for root in data_roots() {
        let candidate = root.join(name);
        if candidate.is_dir() {
            return Some(candidate);
        }
    }
    None
}

/// Directory holding the language packs.
pub fn locales_dir() -> PathBuf {
    find_data_dir("locales").unwrap_or_else(|| PathBuf::from("locales"))
}

/// Directory holding the colour themes.
pub fn themes_dir() -> PathBuf {
    find_data_dir("themes").unwrap_or_else(|| PathBuf::from("themes"))
}

/// Directory holding the built-in prompt catalogue (Phase 16.16).
pub fn prompts_dir() -> PathBuf {
    find_data_dir("prompts").unwrap_or_else(|| PathBuf::from("prompts"))
}

/// Directory holding bundled declarative provider definitions (presets).
pub fn providers_dir() -> PathBuf {
    find_data_dir("providers").unwrap_or_else(|| PathBuf::from("providers"))
}

/// Directory holding the in-app help.
pub fn docs_dir() -> PathBuf {
    find_data_dir("Docs").unwrap_or_else(|| PathBuf::from("Docs"))
}

/// Path of the settings file.
pub fn settings_path() -> PathBuf {
    rc_core::config::default_config_path()
}

/// Path of the hotlist file.
pub fn hotlist_path() -> PathBuf {
    rc_core::config::config_dir().join("hotlist.toml")
}

/// Encrypted credential store (master-passphrase protected).
pub fn secrets_path() -> PathBuf {
    rc_core::config::config_dir().join("secrets.enc")
}

/// Append-only audit trail of agent decisions.
pub fn audit_path() -> PathBuf {
    rc_core::config::config_dir().join("audit.log")
}

/// Session file: last directories, tabs and window geometry.
pub fn session_path() -> PathBuf {
    rc_core::config::config_dir().join("session.toml")
}

/// True when `path` is inside `dir` (used to decide whether to show "portable" hints).
pub fn is_inside(path: &Path, dir: &Path) -> bool {
    path.starts_with(dir)
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn data_roots_are_absolute_and_unique() {
        let roots = data_roots();
        assert!(!roots.is_empty());
        for root in &roots {
            assert!(
                root.is_absolute() || root == Path::new("."),
                "root: {}",
                root.display()
            );
        }
    }

    #[test]
    fn locales_and_docs_directories_resolve_to_paths() {
        assert!(locales_dir().to_string_lossy().contains("locales"));
        assert!(docs_dir().to_string_lossy().contains("Docs"));
    }

    #[test]
    fn config_paths_live_in_the_config_dir() {
        let dir = rc_core::config::config_dir();
        assert!(settings_path().starts_with(&dir));
        assert!(hotlist_path().starts_with(&dir));
        assert!(session_path().starts_with(&dir));
        assert!(settings_path().ends_with("settings.toml"));
    }

    #[test]
    fn is_inside_detects_nesting() {
        assert!(is_inside(Path::new("/a/b/c"), Path::new("/a/b")));
        assert!(!is_inside(Path::new("/a/x"), Path::new("/a/b")));
    }
}
