//! Run one caller in a child process with Git and application paths under a tempdir.

use git2::ConfigLevel;
use std::path::Path;
use std::process::Command;

pub fn with_git_profile(
    test_name: &str,
    config: &str,
    credentials: &str,
    check: impl FnOnce(&Path),
) {
    const PROFILE: &str = "RCOMMANDER_TEST_GIT_PROFILE";
    if let Some(profile) = std::env::var_os(PROFILE) {
        let profile = Path::new(&profile);
        // SAFETY: --exact runs only this test in a fresh child. No other code
        // in it calls libgit2 until all search paths have been redirected.
        unsafe {
            for level in [
                ConfigLevel::System,
                ConfigLevel::Global,
                ConfigLevel::XDG,
                ConfigLevel::ProgramData,
            ] {
                git2::opts::set_search_path(level, profile).unwrap();
            }
        }
        check(profile);
        return;
    }

    let profile = tempfile::tempdir().unwrap();
    let path = profile.path();
    std::fs::write(path.join(".gitconfig"), config).unwrap();
    std::fs::write(path.join(".git-credentials"), credentials).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test_name])
        .current_dir(path)
        .env(PROFILE, path)
        .env("HOME", path)
        .env("USERPROFILE", path)
        .env("XDG_CONFIG_HOME", path)
        .env("GIT_CONFIG_GLOBAL", path.join(".gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_CONFIG_SYSTEM")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env("RCOMMANDER_CONFIG_DIR", path.join("rcommander"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed;"),
        "expected the isolated test {test_name} to pass:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
