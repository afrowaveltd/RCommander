//! Owner CLI for household preservation, recovery and portability (Milestone 2E.11).
//!
//! Commands operate on the profile named by `RCOMMANDER_CONFIG_DIR` and never delete or overwrite
//! an existing household, package or storage directory. `--confirm` is required for every state
//! change. `--json` emits machine-readable output with stable error codes and consequences.

use crate::household_runtime;
use rc_core::config::config_dir;
use rc_runtime::household::lease::lease_status;
use rc_runtime::household::package::{
    RestoreOptions, export_package, preview_restore, restore_package, verify_package,
};
use rc_runtime::household::snapshot::{
    SnapshotKind, automatic_tick, create_snapshot, snapshot_status, update_policy, verify_snapshot,
};
use rc_runtime::household::{
    ConfigureStorageOptions, HouseholdError, HouseholdLocalConfig, HouseholdRuntime,
    configure_storage, household_table_counts, legacy_snapshots_dir, recover, status,
    verify_household_integrity,
};
use serde_json::{Value, json};

const EXIT_OK: i32 = 0;
const EXIT_FAILED: i32 = 1;
const EXIT_USAGE: i32 = 2;

struct CliError {
    code: String,
    message: String,
    exit: i32,
}

impl CliError {
    fn usage(message: impl Into<String>) -> Self {
        Self {
            code: "usage".into(),
            message: message.into(),
            exit: EXIT_USAGE,
        }
    }

    fn failed(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            exit: EXIT_FAILED,
        }
    }
}

impl From<HouseholdError> for CliError {
    fn from(error: HouseholdError) -> Self {
        Self::failed(error.code(), error.message())
    }
}

#[derive(Default)]
struct Options {
    json: bool,
    confirm: bool,
    adopt_profile: bool,
    recover: bool,
    enabled: Option<bool>,
    kind: Option<String>,
    interval: Option<i64>,
    hourly: Option<usize>,
    daily: Option<usize>,
    weekly: Option<usize>,
    pre_keep: Option<usize>,
    target_storage: Option<std::path::PathBuf>,
    positional: Vec<String>,
}

fn take_value(args: &[String], index: &mut usize, label: &str) -> Result<String, CliError> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| CliError::usage(format!("missing value for {label}")))
}

fn parse(args: &[String]) -> Result<Options, CliError> {
    let mut options = Options::default();
    let mut index = 0;
    while index < args.len() {
        let argument = &args[index];
        match argument.as_str() {
            "--json" => options.json = true,
            "--confirm" => options.confirm = true,
            "--adopt-profile" => options.adopt_profile = true,
            "--recover" => options.recover = true,
            "--target-storage" => {
                options.target_storage = Some(std::path::PathBuf::from(take_value(
                    args,
                    &mut index,
                    "--target-storage",
                )?))
            }
            "--enabled" => {
                let value = take_value(args, &mut index, "--enabled")?;
                options.enabled = Some(match value.to_ascii_lowercase().as_str() {
                    "on" | "true" | "yes" => true,
                    "off" | "false" | "no" => false,
                    _ => return Err(CliError::usage("--enabled expects on or off")),
                });
            }
            "--kind" => options.kind = Some(take_value(args, &mut index, "--kind")?),
            "--interval" => {
                options.interval = Some(
                    take_value(args, &mut index, "--interval")?
                        .parse()
                        .map_err(|_| CliError::usage("--interval expects seconds"))?,
                )
            }
            "--hourly" => {
                options.hourly = Some(
                    take_value(args, &mut index, "--hourly")?
                        .parse()
                        .map_err(|_| CliError::usage("--hourly expects an integer"))?,
                )
            }
            "--daily" => {
                options.daily = Some(
                    take_value(args, &mut index, "--daily")?
                        .parse()
                        .map_err(|_| CliError::usage("--daily expects an integer"))?,
                )
            }
            "--weekly" => {
                options.weekly = Some(
                    take_value(args, &mut index, "--weekly")?
                        .parse()
                        .map_err(|_| CliError::usage("--weekly expects an integer"))?,
                )
            }
            "--pre-keep" => {
                options.pre_keep = Some(
                    take_value(args, &mut index, "--pre-keep")?
                        .parse()
                        .map_err(|_| CliError::usage("--pre-keep expects an integer"))?,
                )
            }
            other if other.starts_with("--") => {
                return Err(CliError::usage(format!("unknown option `{other}`")));
            }
            other => options.positional.push(other.to_string()),
        }
        index += 1;
    }
    Ok(options)
}

fn require_confirm(options: &Options, action: &str) -> Result<(), CliError> {
    if options.confirm {
        Ok(())
    } else {
        Err(CliError::usage(format!(
            "{action} changes durable household state and requires --confirm"
        )))
    }
}

fn positional(options: &Options, index: usize, label: &str) -> Result<String, CliError> {
    options
        .positional
        .get(index)
        .cloned()
        .ok_or_else(|| CliError::usage(format!("missing {label}")))
}

fn now() -> i64 {
    chrono::Local::now().timestamp()
}

fn emit(value: Value, json_output: bool) -> i32 {
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into())
        );
    } else if let Some(data) = value.get("data") {
        println!(
            "{}",
            serde_json::to_string_pretty(data).unwrap_or_else(|_| "{}".into())
        );
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into())
        );
    }
    EXIT_OK
}

fn print_error(error: &CliError, json_output: bool) -> i32 {
    if json_output {
        println!(
            "{}",
            json!({"ok": false, "error": {"code": error.code, "message": error.message}})
        );
    } else {
        eprintln!("household: {}: {}", error.code, error.message);
    }
    error.exit
}

pub fn run(args: &[String]) -> Option<i32> {
    if args.first().map(String::as_str) != Some("household") {
        return None;
    }
    let rest = &args[1..];
    let command = rest.first().map(String::as_str).unwrap_or("help");
    let options = match parse(&rest[1..]) {
        Ok(options) => options,
        Err(error) => return Some(print_error(&error, false)),
    };
    let json_output = options.json;
    if matches!(command, "help" | "--help" | "-h") {
        println!(
            "usage: rcommander household status|recover|storage show|storage set <path> [--adopt-profile] [--recover] --confirm|check-out --confirm|check-in <path> --confirm|move-out <package> --confirm|verify <package>|preview <package> [--target-storage <path>]|move-in <package> [--target-storage <path>] --confirm|snapshot now [--kind manual|pre-migration] --confirm|snapshots|snapshot verify <file>|snapshot config ... [--json] [--confirm]"
        );
        return Some(EXIT_OK);
    }
    let result = execute(command, &options);
    match result {
        Ok(value) => Some(emit(value, json_output)),
        Err(error) => Some(print_error(&error, json_output)),
    }
}

fn execute(command: &str, options: &Options) -> Result<Value, CliError> {
    let profile_dir = config_dir();
    let (host_store, _profile_id) = household_runtime::open_host_store(&profile_dir)?;
    let timestamp = now();
    match command {
        "status" => {
            let value = status(&profile_dir, &host_store, timestamp)?;
            Ok(json!({"ok": true, "data": value}))
        }
        "check-out" | "close" => {
            // House as hotel: preserve and close the active household without deleting anything.
            require_confirm(options, "household check-out")?;
            let runtime =
                HouseholdRuntime::resolve(&profile_dir, host_store.clone(), options.recover)?;
            verify_household_integrity(&runtime)?;
            let snapshot = create_snapshot(
                &runtime,
                &profile_dir,
                SnapshotKind::PreMigration,
                timestamp,
            )?;
            Ok(json!({
                "ok": true,
                "data": {
                    "household_id": runtime.household_id,
                    "display_name": runtime.manifest.display_name,
                    "storage_path": runtime.storage_path,
                    "snapshot": snapshot.file,
                    "closed": true,
                    "source_preserved": true,
                    "message": "Household verified and preserved. Its storage directory remains independent and can be checked in again later; nothing was deleted."
                }
            }))
        }
        "check-in" => {
            // Open an independent existing household (or prepare an empty one) in this profile.
            require_confirm(options, "household check-in")?;
            let path = positional(options, 0, "household storage path")?;
            let target = std::path::PathBuf::from(path);
            let value = configure_storage(
                &profile_dir,
                &host_store,
                &target,
                ConfigureStorageOptions {
                    adopt_profile: false,
                    confirm: true,
                    recover_unclean: options.recover,
                    now: timestamp,
                },
            )?;
            Ok(json!({"ok": true, "data": value}))
        }
        "recover" => {
            require_confirm(options, "household recover")?;
            let value = recover(&profile_dir, &host_store, timestamp)?;
            Ok(json!({"ok": true, "data": value}))
        }
        "storage" => {
            let subcommand = positional(options, 0, "storage subcommand")?;
            match subcommand.as_str() {
                "show" => {
                    let config = HouseholdLocalConfig::load(&profile_dir)?;
                    let runtime = HouseholdRuntime::resolve(
                        &profile_dir,
                        host_store.clone(),
                        options.recover,
                    )?;
                    let value = json!({
                        "configured_storage_path": config.storage_path,
                        "active_storage_path": runtime.storage_path.as_ref().map(|path| path.to_string_lossy().to_string()),
                        "storage_mode": if runtime.is_portable() { "portable" } else { "profile_local" },
                        "household_id": runtime.household_id,
                        "lease": runtime.storage_path.as_ref().map(|root| lease_status(root)),
                    });
                    Ok(json!({"ok": true, "data": value}))
                }
                "set" | "check-in" => {
                    require_confirm(options, "household storage set")?;
                    let path = positional(options, 1, "storage path")?;
                    let target = std::path::PathBuf::from(path);
                    let value = configure_storage(
                        &profile_dir,
                        &host_store,
                        &target,
                        ConfigureStorageOptions {
                            adopt_profile: options.adopt_profile,
                            confirm: true,
                            recover_unclean: options.recover,
                            now: timestamp,
                        },
                    )?;
                    Ok(json!({"ok": true, "data": value}))
                }
                other => Err(CliError::usage(format!(
                    "unknown storage subcommand `{other}`; expected show or set"
                ))),
            }
        }
        "move-out" | "backup" => {
            require_confirm(options, "household move-out")?;
            let package = std::path::PathBuf::from(positional(options, 0, "package path")?);
            let runtime =
                HouseholdRuntime::resolve(&profile_dir, host_store.clone(), options.recover)?;
            // Pre-migration snapshot before preparing a relocation package.
            let snapshot = create_snapshot(
                &runtime,
                &profile_dir,
                SnapshotKind::PreMigration,
                timestamp,
            )?;
            let verification = export_package(&runtime, &package, None, timestamp)?;
            Ok(json!({
                "ok": true,
                "data": {
                    "package": package.to_string_lossy(),
                    "pre_migration_snapshot": snapshot.file,
                    "verification": verification,
                    "source_untouched": true,
                }
            }))
        }
        "verify" => {
            let package = std::path::PathBuf::from(positional(options, 0, "package path")?);
            let verification = verify_package(&package)?;
            Ok(json!({"ok": true, "data": verification}))
        }
        "preview" => {
            let package = std::path::PathBuf::from(positional(options, 0, "package path")?);
            let preview = preview_restore(
                &profile_dir,
                &host_store,
                &package,
                options.target_storage.as_deref(),
            )?;
            Ok(json!({"ok": true, "data": preview}))
        }
        "move-in" | "restore" => {
            require_confirm(options, "household move-in")?;
            let package = std::path::PathBuf::from(positional(options, 0, "package path")?);
            let receipt = restore_package(
                &profile_dir,
                &host_store,
                &package,
                RestoreOptions {
                    target_storage: options.target_storage.clone(),
                    confirm: true,
                    now: timestamp,
                    available_bytes_override: None,
                },
            )?;
            Ok(json!({"ok": true, "data": receipt}))
        }
        "snapshots" => {
            let runtime =
                HouseholdRuntime::resolve(&profile_dir, host_store.clone(), options.recover)?;
            let config = HouseholdLocalConfig::load(&profile_dir)?;
            let value = snapshot_status(&runtime, &profile_dir, &config, timestamp)?;
            Ok(json!({"ok": true, "data": value}))
        }
        "snapshot" => {
            let subcommand = positional(options, 0, "snapshot subcommand")?;
            match subcommand.as_str() {
                "now" => {
                    require_confirm(options, "household snapshot now")?;
                    let runtime = HouseholdRuntime::resolve(
                        &profile_dir,
                        host_store.clone(),
                        options.recover,
                    )?;
                    let kind = match options.kind.as_deref() {
                        Some(code) => SnapshotKind::parse(code).ok_or_else(|| {
                            CliError::usage(format!("unknown snapshot kind `{code}`"))
                        })?,
                        None => SnapshotKind::Manual,
                    };
                    let entry = create_snapshot(&runtime, &profile_dir, kind, timestamp)?;
                    Ok(json!({"ok": true, "data": entry}))
                }
                "auto" => {
                    require_confirm(options, "household snapshot auto")?;
                    let runtime = HouseholdRuntime::resolve(
                        &profile_dir,
                        host_store.clone(),
                        options.recover,
                    )?;
                    let value = automatic_tick(&runtime, &profile_dir, timestamp)?;
                    Ok(json!({"ok": true, "data": value}))
                }
                "verify" => {
                    let file = positional(options, 1, "snapshot file")?;
                    let runtime = HouseholdRuntime::resolve(
                        &profile_dir,
                        host_store.clone(),
                        options.recover,
                    )?;
                    let directory = runtime.snapshots_dir(&profile_dir);
                    let verification = verify_snapshot(&directory, &file)?;
                    Ok(json!({"ok": true, "data": verification}))
                }
                "config" => {
                    require_confirm(options, "household snapshot config")?;
                    let mut policy = HouseholdLocalConfig::load(&profile_dir)?.snapshots;
                    if let Some(enabled) = options.enabled {
                        policy.enabled = enabled;
                    }
                    if let Some(interval) = options.interval {
                        policy.interval_seconds = interval;
                    }
                    if let Some(value) = options.hourly {
                        policy.hourly_keep = value;
                    }
                    if let Some(value) = options.daily {
                        policy.daily_keep = value;
                    }
                    if let Some(value) = options.weekly {
                        policy.weekly_keep = value;
                    }
                    if let Some(value) = options.pre_keep {
                        policy.pre_migration_keep = value;
                    }
                    let updated = update_policy(&profile_dir, policy)?;
                    Ok(json!({"ok": true, "data": updated}))
                }
                other => Err(CliError::usage(format!(
                    "unknown snapshot subcommand `{other}`; expected now, auto, verify or config"
                ))),
            }
        }
        "list" | "inspect" => {
            let runtime =
                HouseholdRuntime::resolve(&profile_dir, host_store.clone(), options.recover)?;
            let counts = household_table_counts(&runtime.store)?;
            let value = json!({
                "household_id": runtime.household_id,
                "display_name": runtime.manifest.display_name,
                "storage_path": runtime.storage_path,
                "profile_id_binding": runtime.profile_id,
                "counts": counts,
                "legacy_snapshots_dir": legacy_snapshots_dir(&profile_dir),
            });
            Ok(json!({"ok": true, "data": value}))
        }
        other => Err(CliError::usage(format!(
            "unknown household subcommand `{other}`; run `rcommander household help`"
        ))),
    }
}
