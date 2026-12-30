//! Host-profile wiring for the household services used by the CLI and external MCP process.

use rc_runtime::durable_tasks::SqliteTaskStore;
use rc_runtime::external_sessions::ExternalSessionService;
use rc_runtime::household::{HouseholdError, HouseholdRuntime};
use rc_runtime::session_store::{SESSION_DATABASE_FILE, profile_identity};
use std::path::Path;

pub fn open_host_store(profile_dir: &Path) -> Result<(SqliteTaskStore, String), HouseholdError> {
    std::fs::create_dir_all(profile_dir).map_err(|error| {
        HouseholdError::new(
            "household_unavailable",
            format!("Profile directory is unavailable: {error}"),
        )
    })?;
    let profile_id = profile_identity(profile_dir);
    let store =
        SqliteTaskStore::open_for_profile(profile_dir.join(SESSION_DATABASE_FILE), &profile_id)
            .map_err(HouseholdError::from)?;
    Ok((store, profile_id))
}

pub fn host_external(
    store: &SqliteTaskStore,
    profile_dir: &Path,
    profile_id: &str,
) -> ExternalSessionService {
    ExternalSessionService::new(
        store.clone(),
        profile_dir.join("task-evidence"),
        profile_id.to_string(),
    )
}

pub fn resolve_runtime(
    profile_dir: &Path,
    host_store: &SqliteTaskStore,
    recover_unclean: bool,
) -> Result<HouseholdRuntime, HouseholdError> {
    HouseholdRuntime::resolve(profile_dir, host_store.clone(), recover_unclean)
}
