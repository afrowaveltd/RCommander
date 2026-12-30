//! Native owner workflows for household preservation, recovery and portability (Milestone 2E.11).
//!
//! The Token House window's Household Preservation section and the app's periodic snapshot tick
//! call these methods. Every durable effect goes through [`rc_runtime::household`], the same
//! headless contracts as `rcommander household ...`.

use super::Model;
use rc_runtime::household::package::{
    RestoreOptions, export_package, preview_restore, restore_package, verify_package,
};
use rc_runtime::household::snapshot::{
    SnapshotKind, automatic_tick, create_snapshot, update_policy,
};
use rc_runtime::household::{
    ConfigureStorageOptions, HouseholdError, HouseholdLocalConfig, HouseholdStatus, SnapshotPolicy,
    configure_storage, recover, status_with_runtime,
};
use std::path::PathBuf;

impl Model {
    fn household_set_error(&mut self, error: HouseholdError) {
        self.home.household_error = Some((error.code().to_string(), error.message().to_string()));
        self.home.error = None;
        self.home.status = None;
    }

    fn household_set_status(&mut self, message: impl Into<String>) {
        self.home.status = Some(message.into());
        self.home.household_error = None;
    }

    fn household_host_store(&mut self) -> Option<rc_runtime::durable_tasks::SqliteTaskStore> {
        self.durable_task_store.clone()
    }

    /// Refresh the household preservation panel from the active runtime/config.
    pub(crate) fn household_refresh_ui(&mut self, now: i64) {
        let config_dir = self.config_dir();
        let result = (|| -> Result<HouseholdStatus, HouseholdError> {
            let runtime = self.household_runtime()?;
            status_with_runtime(&runtime, &config_dir, now)
        })();
        match result {
            Ok(status) => {
                if !self.home.household_policy_loaded {
                    let policy = status.snapshots.policy.clone();
                    self.home.household_snapshot_enabled = policy.enabled;
                    self.home.household_snapshot_interval = policy.interval_seconds.to_string();
                    self.home.household_snapshot_hourly = policy.hourly_keep.to_string();
                    self.home.household_snapshot_daily = policy.daily_keep.to_string();
                    self.home.household_snapshot_weekly = policy.weekly_keep.to_string();
                    self.home.household_snapshot_pre_keep = policy.pre_migration_keep.to_string();
                    self.home.household_policy_loaded = true;
                }
                if let Some(path) = status.storage_path.as_ref()
                    && self.home.household_storage_input.trim().is_empty()
                {
                    self.home.household_storage_input = path.clone();
                }
                self.home.household_status = Some(status);
                self.home.household_error = None;
            }
            Err(error) => {
                self.home.household_status = None;
                self.home.household_error =
                    Some((error.code().to_string(), error.message().to_string()));
            }
        }
    }

    /// Apply a household storage location (create empty, adopt profile data, or open existing).
    pub fn household_storage_apply(&mut self) -> bool {
        let Some(store) = self.household_host_store() else {
            self.household_set_error(HouseholdError::new(
                "household_unavailable",
                "The profile session database is unavailable.",
            ));
            return false;
        };
        let input = self.home.household_storage_input.trim().to_string();
        if input.is_empty() {
            self.household_set_error(HouseholdError::new(
                "household_invalid_arguments",
                "Enter a household storage directory path.",
            ));
            return false;
        }
        let profile_dir = self.config_dir();
        let now = chrono::Local::now().timestamp();
        match configure_storage(
            &profile_dir,
            &store,
            &PathBuf::from(&input),
            ConfigureStorageOptions {
                adopt_profile: self.home.household_adopt_profile,
                confirm: self.home.household_confirm,
                recover_unclean: false,
                now,
            },
        ) {
            Ok(status) => {
                self.invalidate_household_runtime();
                self.home_residence_service = None;
                self.home.form_for = None;
                self.home.household_status = Some(status);
                self.home.household_policy_loaded = false;
                self.home.household_confirm = false;
                self.household_set_status(self.t("residence.household.storage_applied"));
                self.home_refresh();
                true
            }
            Err(error) => {
                self.household_set_error(error);
                false
            }
        }
    }

    /// Move House Out: pre-migration snapshot + verified portable package. Non-destructive.
    pub fn household_move_out(&mut self) -> bool {
        let package = self.home.household_package_input.trim().to_string();
        if package.is_empty() {
            self.household_set_error(HouseholdError::new(
                "household_invalid_arguments",
                "Enter a destination package path (for example move-house.rchh).",
            ));
            return false;
        }
        let profile_dir = self.config_dir();
        let now = chrono::Local::now().timestamp();
        let result =
            (|| -> Result<rc_runtime::household::package::PackageVerification, HouseholdError> {
                let runtime = self.household_runtime()?;
                create_snapshot(&runtime, &profile_dir, SnapshotKind::PreMigration, now)?;
                export_package(&runtime, &PathBuf::from(&package), None, now)
            })();
        match result {
            Ok(verification) => {
                self.home.household_verification = Some(verification);
                self.home.household_preview = None;
                self.household_set_status(format!(
                    "{}: {}",
                    self.t("residence.household.move_out_done"),
                    package
                ));
                self.household_refresh_ui(now);
                true
            }
            Err(error) => {
                self.household_set_error(error);
                false
            }
        }
    }

    /// Verify a household package without changing anything.
    pub fn household_verify_package(&mut self) -> bool {
        let package = self.home.household_package_input.trim().to_string();
        if package.is_empty() {
            self.household_set_error(HouseholdError::new(
                "household_invalid_arguments",
                "Enter a package path to verify.",
            ));
            return false;
        }
        match verify_package(&PathBuf::from(&package)) {
            Ok(verification) => {
                self.home.household_verification = Some(verification);
                self.household_set_status(self.t("residence.household.verify_ok"));
                true
            }
            Err(error) => {
                self.home.household_verification = None;
                self.household_set_error(error);
                false
            }
        }
    }

    /// Preview restoring a package into this profile without activating it.
    pub fn household_preview_restore(&mut self) -> bool {
        let package = self.home.household_package_input.trim().to_string();
        if package.is_empty() {
            self.household_set_error(HouseholdError::new(
                "household_invalid_arguments",
                "Enter a package path to preview.",
            ));
            return false;
        }
        let Some(store) = self.household_host_store() else {
            self.household_set_error(HouseholdError::new(
                "household_unavailable",
                "The profile session database is unavailable.",
            ));
            return false;
        };
        let target = {
            let raw = self.home.household_target_storage_input.trim();
            if raw.is_empty() {
                None
            } else {
                Some(PathBuf::from(raw))
            }
        };
        let profile_dir = self.config_dir();
        match preview_restore(
            &profile_dir,
            &store,
            &PathBuf::from(&package),
            target.as_deref(),
        ) {
            Ok(preview) => {
                self.home.household_verification = Some(preview.verification.clone());
                self.home.household_preview = Some(preview);
                self.household_set_status(self.t("residence.household.preview_ready"));
                true
            }
            Err(error) => {
                self.home.household_preview = None;
                self.household_set_error(error);
                false
            }
        }
    }

    /// Move House In: restore a verified package into this clean profile (or target storage).
    pub fn household_move_in(&mut self) -> bool {
        let package = self.home.household_package_input.trim().to_string();
        if package.is_empty() {
            self.household_set_error(HouseholdError::new(
                "household_invalid_arguments",
                "Enter a package path to restore.",
            ));
            return false;
        }
        let Some(store) = self.household_host_store() else {
            self.household_set_error(HouseholdError::new(
                "household_unavailable",
                "The profile session database is unavailable.",
            ));
            return false;
        };
        let target = {
            let raw = self.home.household_target_storage_input.trim();
            if raw.is_empty() {
                None
            } else {
                Some(PathBuf::from(raw))
            }
        };
        let profile_dir = self.config_dir();
        let now = chrono::Local::now().timestamp();
        match restore_package(
            &profile_dir,
            &store,
            &PathBuf::from(&package),
            RestoreOptions {
                target_storage: target,
                confirm: self.home.household_confirm,
                now,
                available_bytes_override: None,
            },
        ) {
            Ok(receipt) => {
                self.invalidate_household_runtime();
                self.home_residence_service = None;
                self.home.form_for = None;
                self.home.household_confirm = false;
                self.home.household_preview = None;
                self.home.household_policy_loaded = false;
                self.home.household_storage_input = receipt.target_storage.clone();
                self.household_set_status(format!(
                    "{}: {} ({})",
                    self.t("residence.household.move_in_done"),
                    receipt.display_name,
                    receipt.household_id
                ));
                self.home_refresh();
                true
            }
            Err(error) => {
                self.household_set_error(error);
                false
            }
        }
    }

    /// Create a verified manual snapshot immediately.
    pub fn household_snapshot_now(&mut self) -> bool {
        let profile_dir = self.config_dir();
        let now = chrono::Local::now().timestamp();
        let result = (|| -> Result<(), HouseholdError> {
            let runtime = self.household_runtime()?;
            create_snapshot(&runtime, &profile_dir, SnapshotKind::Manual, now)?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.household_set_status(self.t("residence.household.snapshot_done"));
                self.household_refresh_ui(now);
                true
            }
            Err(error) => {
                self.household_set_error(error);
                false
            }
        }
    }

    /// Save snapshot policy from the panel fields.
    pub fn household_save_snapshot_policy(&mut self) -> bool {
        let interval = match self.home.household_snapshot_interval.trim().parse::<i64>() {
            Ok(value) => value,
            Err(_) => {
                self.household_set_error(HouseholdError::new(
                    "household_invalid_arguments",
                    "Snapshot interval must be a number of seconds.",
                ));
                return false;
            }
        };
        let parse_usize = |value: &str| value.trim().parse::<usize>().ok();
        let Some(hourly) = parse_usize(&self.home.household_snapshot_hourly) else {
            self.household_set_error(HouseholdError::new(
                "household_invalid_arguments",
                "Hourly retention must be an integer.",
            ));
            return false;
        };
        let Some(daily) = parse_usize(&self.home.household_snapshot_daily) else {
            self.household_set_error(HouseholdError::new(
                "household_invalid_arguments",
                "Daily retention must be an integer.",
            ));
            return false;
        };
        let Some(weekly) = parse_usize(&self.home.household_snapshot_weekly) else {
            self.household_set_error(HouseholdError::new(
                "household_invalid_arguments",
                "Weekly retention must be an integer.",
            ));
            return false;
        };
        let Some(pre_keep) = parse_usize(&self.home.household_snapshot_pre_keep) else {
            self.household_set_error(HouseholdError::new(
                "household_invalid_arguments",
                "Pre-migration retention must be an integer.",
            ));
            return false;
        };
        let policy = SnapshotPolicy {
            enabled: self.home.household_snapshot_enabled,
            interval_seconds: interval,
            hourly_keep: hourly,
            daily_keep: daily,
            weekly_keep: weekly,
            pre_migration_keep: pre_keep,
        };
        match update_policy(&self.config_dir(), policy) {
            Ok(policy) => {
                self.home.household_snapshot_interval = policy.interval_seconds.to_string();
                self.home.household_snapshot_hourly = policy.hourly_keep.to_string();
                self.home.household_snapshot_daily = policy.daily_keep.to_string();
                self.home.household_snapshot_weekly = policy.weekly_keep.to_string();
                self.home.household_snapshot_pre_keep = policy.pre_migration_keep.to_string();
                self.household_set_status(self.t("residence.household.policy_saved"));
                self.household_refresh_ui(chrono::Local::now().timestamp());
                true
            }
            Err(error) => {
                self.household_set_error(error);
                false
            }
        }
    }

    /// Explicit recovery: complete/rollback interrupted migrations and verify/clear a stale lease.
    pub fn household_recover(&mut self) -> bool {
        let Some(store) = self.household_host_store() else {
            self.household_set_error(HouseholdError::new(
                "household_unavailable",
                "The profile session database is unavailable.",
            ));
            return false;
        };
        let profile_dir = self.config_dir();
        let now = chrono::Local::now().timestamp();
        match recover(&profile_dir, &store, now) {
            Ok(status) => {
                self.invalidate_household_runtime();
                self.home_residence_service = None;
                self.home.form_for = None;
                self.home.household_status = Some(status);
                self.household_set_status(self.t("residence.household.recovered"));
                self.home_refresh();
                true
            }
            Err(error) => {
                self.household_set_error(error);
                false
            }
        }
    }

    /// Periodic automatic snapshot tick driven by the GUI update loop (throttled to once a minute).
    pub fn poll_household_snapshots(&mut self) -> bool {
        let now = chrono::Local::now().timestamp();
        if let Some(last) = self.home.household_last_tick_at
            && now.saturating_sub(last) < 60
        {
            return false;
        }
        self.home.household_last_tick_at = Some(now);
        if self.durable_task_store.is_none() {
            return false;
        }
        let profile_dir = self.config_dir();
        let result = (|| -> Result<(), HouseholdError> {
            let runtime = self.household_runtime()?;
            let _ = automatic_tick(&runtime, &profile_dir, now)?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.home.household_error = None;
                if self.show_home_window {
                    self.household_refresh_ui(now);
                }
            }
            Err(error) => {
                self.home.household_error =
                    Some((error.code().to_string(), error.message().to_string()));
            }
        }
        true
    }

    pub fn household_current_policy(&self) -> SnapshotPolicy {
        HouseholdLocalConfig::load(&self.config_dir())
            .map(|config| config.snapshots)
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use crate::model::Model;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_runtime::durable_tasks::SqliteTaskStore;
    use rc_runtime::residence::{CreateResidentRequest, ResidenceService, ResidentKind};
    use rc_runtime::session_store::{SESSION_DATABASE_FILE, profile_identity};
    use tempfile::TempDir;

    struct Fixture {
        dir: TempDir,
        profile_dir: std::path::PathBuf,
        store: SqliteTaskStore,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let profile_dir = dir.path().join("profile");
            std::fs::create_dir_all(&profile_dir).unwrap();
            let profile_id = profile_identity(&profile_dir);
            let store = SqliteTaskStore::open_for_profile(
                profile_dir.join(SESSION_DATABASE_FILE),
                &profile_id,
            )
            .unwrap();
            Self {
                dir,
                profile_dir,
                store,
            }
        }

        fn open_model(&self) -> Model {
            let mut model = Model::for_test(
                Settings::default(),
                Location::local(self.dir.path()),
                Location::local(self.dir.path()),
            );
            model.durable_task_store = Some(self.store.clone());
            model.config_dir_override = Some(self.profile_dir.clone());
            model.task_evidence_root = Some(self.profile_dir.join("task-evidence"));
            model
        }
    }

    #[test]
    fn household_panel_workflow_adopts_storage_exports_and_restores_into_clean_profile() {
        let fixture_a = Fixture::new();
        let mut model_a = fixture_a.open_model();
        assert_eq!(model_a.open_home_window(), crate::model::CommandOutcome::Ok);
        model_a.home.owner_name = "Slávek".into();
        assert!(model_a.home_create_owner());
        let legacy_residence = ResidenceService::new(
            fixture_a.store.clone(),
            rc_runtime::external_sessions::ExternalSessionService::new(
                fixture_a.store.clone(),
                fixture_a.profile_dir.join("task-evidence"),
                profile_identity(&fixture_a.profile_dir),
            ),
            fixture_a.profile_dir.clone(),
        );
        let agent = legacy_residence
            .create_resident(
                CreateResidentRequest {
                    owner_kind: ResidentKind::Agent,
                    owner_id: "agent.alpha".into(),
                    display_name: "Alpha".into(),
                    room_name: Some("Alpha's room".into()),
                    storage_quota_bytes: None,
                    create_default_folders: true,
                },
                1_700_000_000,
            )
            .unwrap();
        legacy_residence
            .storage_write_text(
                &agent.resident_id,
                "Personal/note.txt",
                "kept",
                1_700_000_001,
            )
            .unwrap();

        // Storage change requires the explicit confirmation checkbox.
        let storage = fixture_a.dir.path().join("portable-household");
        model_a.home.household_storage_input = storage.to_string_lossy().to_string();
        model_a.home.household_adopt_profile = true;
        assert!(!model_a.household_storage_apply());
        assert_eq!(
            model_a.home.household_error.as_ref().unwrap().0,
            "household_confirmation_required"
        );
        assert!(!storage.exists());
        model_a.home.household_confirm = true;
        assert!(model_a.household_storage_apply());
        assert!(!model_a.home.household_confirm);
        let status = model_a.home.household_status.as_ref().unwrap();
        assert_eq!(status.storage_mode, "portable");
        assert_eq!(status.residents, 2);
        assert!(status.snapshots.recovery_available);
        let household_id = status.household_id.clone().unwrap();

        // Export through the window contract.
        let package = fixture_a.dir.path().join("move-house.rchh");
        model_a.home.household_package_input = package.to_string_lossy().to_string();
        assert!(model_a.household_move_out());
        assert!(package.is_file());
        assert!(model_a.home.household_verification.is_some());
        assert!(model_a.household_verify_package());

        // Preview into a clean second profile.
        let fixture_b = Fixture::new();
        let mut model_b = fixture_b.open_model();
        model_b.home.household_package_input = package.to_string_lossy().to_string();
        assert!(model_b.household_preview_restore());
        let preview = model_b.home.household_preview.as_ref().unwrap();
        assert!(preview.can_restore, "{:?}", preview.conflicts);

        // Move In requires confirmation and then activates the restored household.
        assert!(!model_b.household_move_in());
        assert_eq!(
            model_b.home.household_error.as_ref().unwrap().0,
            "household_confirmation_required"
        );
        model_b.home.household_confirm = true;
        assert!(model_b.household_move_in());
        let restored = model_b
            .home
            .household_status
            .as_ref()
            .unwrap_or_else(|| {
                panic!(
                    "household status missing after move-in: household_error={:?} home_error={:?} status={:?}",
                    model_b.home.household_error, model_b.home.error, model_b.home.status
                )
            });
        assert_eq!(
            restored.household_id.as_deref(),
            Some(household_id.as_str())
        );
        assert_eq!(restored.storage_mode, "portable");
        assert_eq!(restored.residents, 2);
        assert!(restored.snapshots.recovery_available);
        let runtime = model_b.household_runtime().unwrap();
        assert_eq!(runtime.household_id, household_id);
        let kept = runtime
            .residence_service_with_boot(
                &rc_runtime::external_sessions::ExternalSessionService::new(
                    fixture_b.store.clone(),
                    fixture_b.profile_dir.join("task-evidence"),
                    profile_identity(&fixture_b.profile_dir),
                ),
                "boot-test",
            )
            .storage_read_text(&agent.resident_id, "Personal/note.txt")
            .unwrap();
        assert_eq!(kept["content"], "kept");

        // Snapshot policy is validated and manual snapshots succeed.
        model_b.home.household_snapshot_interval = "10".into();
        assert!(!model_b.household_save_snapshot_policy());
        assert_eq!(
            model_b.home.household_error.as_ref().unwrap().0,
            "household_invalid_arguments"
        );
        model_b.home.household_snapshot_interval = "3600".into();
        model_b.home.household_snapshot_hourly = "3".into();
        assert!(model_b.household_save_snapshot_policy());
        assert_eq!(model_b.household_current_policy().hourly_keep, 3);
        let before = model_b
            .home
            .household_status
            .as_ref()
            .unwrap()
            .snapshots
            .snapshots
            .len();
        assert!(model_b.household_snapshot_now());
        let after = model_b
            .home
            .household_status
            .as_ref()
            .unwrap()
            .snapshots
            .snapshots
            .len();
        assert!(after >= before);
        assert!(model_b.household_recover());
        assert!(model_b.home.household_error.is_none());
    }

    #[test]
    fn automatic_snapshot_tick_is_throttled_and_preserves_state_on_success() {
        let fixture = Fixture::new();
        let mut model = fixture.open_model();
        assert_eq!(model.open_home_window(), crate::model::CommandOutcome::Ok);
        model.home.owner_name = "Slávek".into();
        assert!(model.home_create_owner());
        assert!(model.poll_household_snapshots());
        // Immediately after a tick it is throttled.
        assert!(!model.poll_household_snapshots());
        let runtime = model.household_runtime().unwrap();
        let status = rc_runtime::household::status_with_runtime(
            &runtime,
            &fixture.profile_dir,
            chrono::Local::now().timestamp(),
        )
        .unwrap();
        assert!(status.snapshots.recovery_available);
    }
}
