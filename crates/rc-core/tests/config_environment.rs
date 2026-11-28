use rc_core::config::{config_dir, default_config_path};
use std::path::PathBuf;
use std::process::Command;

#[test]
fn config_path_honours_environment_override() {
    const EXPECTED: &str = "RCOMMANDER_TEST_EXPECTED_CONFIG_DIR";
    if let Some(expected) = std::env::var_os(EXPECTED) {
        let expected = PathBuf::from(expected);
        assert_eq!(config_dir(), expected);
        assert_eq!(default_config_path(), expected.join("settings.toml"));
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "config_path_honours_environment_override"])
        .env("RCOMMANDER_CONFIG_DIR", dir.path())
        .env(EXPECTED, dir.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed;"),
        "isolated configuration test failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
