//! Regression guard for the profile-isolation incident.
//!
//! Every test constructor must isolate all per-profile stores *before* any component
//! resolves a path. These tests drive the real application initialization, settings
//! persistence, Setup Guide progress and audit trail inside the isolated profile and
//! prove that the ambient (production) profile sentinel files stay byte-for-byte unchanged.

use rc_core::config::Settings;
use rc_core::location::Location;
use rcommander::i18n::KeyEchoStrings;
use rcommander::settings_writer::SaveOutcome;
use rcommander::ui::app::RCommanderApp;

fn snapshot(path: &std::path::Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}

fn ambient_snapshot() -> Vec<(std::path::PathBuf, Option<Vec<u8>>)> {
    let dir = rc_core::config::config_dir();
    [
        "settings.toml",
        "audit.log",
        "sessions.toml",
        "setup-guide.json",
        "hotlist.toml",
    ]
    .into_iter()
    .map(|name| {
        let path = dir.join(name);
        (path.clone(), snapshot(&path))
    })
    .collect()
}

fn assert_ambient_unchanged(before: &[(std::path::PathBuf, Option<Vec<u8>>)]) {
    for (path, bytes) in before {
        assert_eq!(
            snapshot(path),
            *bytes,
            "a test touched the ambient user profile file {}",
            path.display()
        );
    }
    let ambient = rc_core::config::config_dir();
    if before.iter().all(|(_, bytes)| bytes.is_none()) {
        // CI supplies an existing empty fixture directory; accept that, but no test may
        // create anything inside the ambient profile directory.
        if let Ok(entries) = std::fs::read_dir(&ambient) {
            let created: Vec<String> = entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            assert!(
                created.is_empty(),
                "a test created files in the ambient user profile directory {}: {created:?}",
                ambient.display()
            );
        }
    }
}

#[test]
fn app_test_constructor_isolates_every_store_and_keeps_production_sentinel_unchanged() {
    let before = ambient_snapshot();
    let ambient = rc_core::config::config_dir();
    let left = tempfile::tempdir().unwrap();
    let right = tempfile::tempdir().unwrap();

    let mut app = RCommanderApp::with_strings(
        Settings::default(),
        Box::new(KeyEchoStrings::default()),
        Location::local(left.path()),
        Location::local(right.path()),
    );

    // Isolation exists from the first moment: the model profile, settings writer, audit and
    // session stores all resolve inside the temporary profile, never in the ambient one.
    let profile = app.model.config_dir().to_path_buf();
    assert_ne!(profile, ambient);
    assert!(
        !profile.starts_with(&ambient),
        "isolated profile {} must not be inside the ambient profile {}",
        profile.display(),
        ambient.display()
    );
    assert!(app.settings_writer.path().starts_with(&profile));
    assert!(app.model.audit().path().starts_with(&profile));
    assert!(app.model.sessions_file().starts_with(&profile));

    // A real settings modification must persist inside the isolated profile only.
    app.model.settings.display.font_size = 17.0;
    app.model.settings_dirty = true;
    assert_eq!(
        app.settings_writer
            .force_save(&app.model.settings, std::time::Instant::now()),
        SaveOutcome::Saved
    );
    let saved = profile.join("settings.toml");
    assert!(
        saved.is_file(),
        "settings were written to {}",
        saved.display()
    );
    assert!(
        std::fs::read_to_string(&saved)
            .unwrap()
            .contains("font_size = 17.0")
    );

    // Setup Guide progress and the audit trail follow the same profile.
    app.model.open_setup_guide(true, None);
    assert!(profile.join("setup-guide.json").is_file());
    app.model.audit().record(
        "test",
        "isolation",
        "sentinel",
        &profile.display().to_string(),
        rc_core::audit::Verdict::Allowed,
        "profile isolation regression",
    );
    assert!(app.model.audit().path().is_file());

    drop(app);
    // The owned temporary profile is cleaned up when the app is dropped.
    assert!(
        !profile.exists(),
        "temporary profile {} was not removed on drop",
        profile.display()
    );
    assert_ambient_unchanged(&before);
}

#[test]
fn model_test_constructors_are_isolated_and_ambient_is_untouched() {
    let before = ambient_snapshot();
    let ambient = rc_core::config::config_dir();
    let dir = tempfile::tempdir().unwrap();

    let model = rcommander::Model::for_test(
        Settings::default(),
        Location::local(dir.path()),
        Location::local(dir.path()),
    );
    let profile = model.config_dir();
    assert_ne!(profile, ambient);
    assert!(model.audit().path().starts_with(&profile));
    assert!(model.sessions_file().starts_with(&profile));
    assert!(model.profile_guard.is_some());
    drop(model);

    let explicit = rcommander::Model::boot_in_profile(
        dir.path().join("explicit-profile"),
        Settings::default(),
        Box::new(KeyEchoStrings::default()),
        Location::local(dir.path()),
        Location::local(dir.path()),
    );
    assert_eq!(explicit.config_dir(), dir.path().join("explicit-profile"));
    assert!(explicit.profile_guard.is_none());
    drop(explicit);

    assert_ambient_unchanged(&before);
}
