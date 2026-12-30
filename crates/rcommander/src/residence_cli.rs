//! Headless owner/CLI surface for Token House residences (Milestone 2E.10).
//!
//! Opens the profile-bound session database and profile directory directly; never boots the GUI,
//! never starts inference and never contacts a network service. Read-only commands are passive;
//! every state change requires `--confirm`, and destructive removal requires `--confirm` plus the
//! separate `--remove-personal-files` confirmation and explains its consequences. External
//! residents manage only their own residence through the stdio MCP tool `rc_residence`; this CLI
//! is the local owner's administration and recovery surface.

use rc_core::config::config_dir;
use rc_runtime::external_sessions::ExternalSessionService;
use rc_runtime::household::HouseholdRuntime;
use rc_runtime::mailbox::MailboxOwnerKind;
use rc_runtime::residence::{
    CreateResidentRequest, DoorSettings, DoorState, RESIDENCE_SCHEMA_VERSION, ResidenceError,
    ResidenceService, ResidentState, RoomUpdateRequest, SetSignRequest, SignAlignment,
    SignVisibility, StorageContentEncoding, WindowAudience, WindowDurability, WindowUpdate,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const EXIT_OK: i32 = 0;
const EXIT_FAILED: i32 = 1;
const EXIT_USAGE: i32 = 2;

const REMOVAL_CONSEQUENCES: &[&str] = &[
    "resident record, room, door, window and door sign are removed",
    "personal storage folder and its files are removed (requires --remove-personal-files)",
    "2E.9 mailbox identity and correspondence are preserved",
    "durable work records and task evidence are preserved",
];

struct CliError {
    code: String,
    message: String,
    exit: i32,
    consequences: Option<Vec<String>>,
}

impl CliError {
    fn usage(message: impl Into<String>) -> Self {
        Self {
            code: "usage".into(),
            message: message.into(),
            exit: EXIT_USAGE,
            consequences: None,
        }
    }

    fn failed(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            exit: EXIT_FAILED,
            consequences: None,
        }
    }

    fn with_consequences(mut self, consequences: &[&str]) -> Self {
        self.consequences = Some(
            consequences
                .iter()
                .map(|line| (*line).to_string())
                .collect(),
        );
        self
    }
}

#[derive(Default)]
struct Options {
    json: bool,
    confirm: bool,
    remove_personal_files: bool,
    durable: bool,
    base64: bool,
    no_default_folders: bool,
    owner_kind: Option<String>,
    owner_id: Option<String>,
    display_name: Option<String>,
    room_name: Option<String>,
    description: Option<String>,
    avatar_text: Option<String>,
    quota_bytes: Option<u64>,
    state: Option<String>,
    selected: Vec<String>,
    note: Option<String>,
    expires_at: Option<i64>,
    expected_revision: Option<u64>,
    text: Option<String>,
    images: Vec<String>,
    text_color: Option<String>,
    background_color: Option<String>,
    alignment: Option<String>,
    visibility: Option<String>,
    preferences: Vec<String>,
    path: Option<String>,
    content: Option<String>,
    viewer: Option<String>,
    limit: Option<usize>,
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
            "--remove-personal-files" => options.remove_personal_files = true,
            "--durable" => options.durable = true,
            "--base64" => options.base64 = true,
            "--no-default-folders" => options.no_default_folders = true,
            "--owner-kind" => {
                options.owner_kind = Some(take_value(args, &mut index, "--owner-kind")?)
            }
            "--owner-id" => options.owner_id = Some(take_value(args, &mut index, "--owner-id")?),
            "--display-name" => {
                options.display_name = Some(take_value(args, &mut index, "--display-name")?)
            }
            "--room-name" => options.room_name = Some(take_value(args, &mut index, "--room-name")?),
            "--description" => {
                options.description = Some(take_value(args, &mut index, "--description")?)
            }
            "--avatar-text" => {
                options.avatar_text = Some(take_value(args, &mut index, "--avatar-text")?)
            }
            "--quota-bytes" => {
                let value = take_value(args, &mut index, "--quota-bytes")?;
                options.quota_bytes = Some(value.parse::<u64>().map_err(|_| {
                    CliError::usage("--quota-bytes expects a non-negative integer")
                })?);
            }
            "--state" => options.state = Some(take_value(args, &mut index, "--state")?),
            "--selected" => options
                .selected
                .push(take_value(args, &mut index, "--selected")?),
            "--note" => options.note = Some(take_value(args, &mut index, "--note")?),
            "--expires-at" => {
                let value = take_value(args, &mut index, "--expires-at")?;
                options.expires_at = Some(
                    value
                        .parse::<i64>()
                        .map_err(|_| CliError::usage("--expires-at expects a unix timestamp"))?,
                );
            }
            "--expected-revision" => {
                let value = take_value(args, &mut index, "--expected-revision")?;
                options.expected_revision = Some(value.parse::<u64>().map_err(|_| {
                    CliError::usage("--expected-revision expects a positive integer")
                })?);
            }
            "--text" => options.text = Some(take_value(args, &mut index, "--text")?),
            "--image" => options
                .images
                .push(take_value(args, &mut index, "--image")?),
            "--text-color" => {
                options.text_color = Some(take_value(args, &mut index, "--text-color")?)
            }
            "--background-color" => {
                options.background_color = Some(take_value(args, &mut index, "--background-color")?)
            }
            "--alignment" => options.alignment = Some(take_value(args, &mut index, "--alignment")?),
            "--visibility" => {
                options.visibility = Some(take_value(args, &mut index, "--visibility")?)
            }
            "--pref" => options
                .preferences
                .push(take_value(args, &mut index, "--pref")?),
            "--path" => options.path = Some(take_value(args, &mut index, "--path")?),
            "--content" => options.content = Some(take_value(args, &mut index, "--content")?),
            "--viewer" => options.viewer = Some(take_value(args, &mut index, "--viewer")?),
            "--limit" => {
                let value = take_value(args, &mut index, "--limit")?;
                options.limit = Some(
                    value
                        .parse::<usize>()
                        .map_err(|_| CliError::usage("--limit expects a non-negative integer"))?,
                );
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
            "{action} changes durable residence state and requires --confirm"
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

fn map_residence_error(error: ResidenceError) -> CliError {
    let mapped = CliError::failed(error.code(), error.message());
    if matches!(
        error.code(),
        "confirmation_required" | "personal_files_confirmation_required"
    ) {
        mapped.with_consequences(REMOVAL_CONSEQUENCES)
    } else {
        mapped
    }
}

fn open_service() -> Result<(HouseholdRuntime, ExternalSessionService, ResidenceService), CliError>
{
    let config_dir = config_dir();
    let (store, profile_id) = crate::household_runtime::open_host_store(&config_dir)
        .map_err(|error| CliError::failed(error.code(), error.message()))?;
    let external = crate::household_runtime::host_external(&store, &config_dir, &profile_id);
    let runtime = crate::household_runtime::resolve_runtime(&config_dir, &store, false)
        .map_err(|error| CliError::failed(error.code(), error.message()))?;
    let service = runtime.residence_service(&external);
    Ok((runtime, external, service))
}

fn print_error(error: &CliError, json_output: bool) -> i32 {
    if json_output {
        let mut payload = json!({
            "ok": false,
            "error": {"code": error.code, "message": error.message}
        });
        if let Some(consequences) = &error.consequences {
            payload["error"]["consequences"] = json!(consequences);
        }
        println!("{payload}");
    } else {
        eprintln!("residence: {}: {}", error.code, error.message);
        if let Some(consequences) = &error.consequences {
            for line in consequences {
                eprintln!("  - {line}");
            }
        }
    }
    error.exit
}

fn emit(value: Value, json_output: bool) -> i32 {
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into())
        );
    } else if let Some(resident) = value.get("data").and_then(Value::as_object)
        && let (Some(id), Some(name)) = (
            resident.get("resident_id").and_then(Value::as_str),
            resident.get("display_name").and_then(Value::as_str),
        )
    {
        println!("resident {id} ({name})");
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into())
        );
    }
    EXIT_OK
}

pub fn run(args: &[String]) -> Option<i32> {
    if args.first().map(String::as_str) != Some("residence") {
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
            "usage: rcommander residence create|list|show|rename|set-room|set-preferences|set-door|set-window|set-sign|clear-sign|enable|disable|remove|set-quota|storage-status|storage-list|storage-mkdir|storage-read|storage-write|storage-delete|household|audit ... [--json] [--confirm]"
        );
        return Some(EXIT_OK);
    }
    let (runtime, _external, service) = match open_service() {
        Ok(service) => service,
        Err(error) => return Some(print_error(&error, json_output)),
    };
    let result = execute(&service, command, &options);
    if result.is_ok() && is_mutating_command(command) {
        // Preserve changed household state automatically (bounded by the configured interval).
        let _ = rc_runtime::household::snapshot::automatic_tick(
            &runtime,
            &config_dir(),
            chrono::Local::now().timestamp(),
        );
    }
    match result {
        Ok(value) => Some(emit(value, json_output)),
        Err(error) => Some(print_error(&error, json_output)),
    }
}

fn is_mutating_command(command: &str) -> bool {
    !matches!(
        command,
        "help"
            | "list"
            | "show"
            | "storage-status"
            | "storage-list"
            | "storage-read"
            | "household"
            | "audit"
    )
}

fn parse_preferences(options: &Options) -> Result<BTreeMap<String, String>, CliError> {
    let mut preferences = BTreeMap::new();
    for entry in &options.preferences {
        let Some((key, value)) = entry.split_once('=') else {
            return Err(CliError::usage(
                "--pref expects key=value (use --pref key= to store an empty value)",
            ));
        };
        preferences.insert(key.to_string(), value.to_string());
    }
    Ok(preferences)
}

fn execute(
    service: &ResidenceService,
    command: &str,
    options: &Options,
) -> Result<Value, CliError> {
    let now = chrono::Local::now().timestamp();
    match command {
        "create" => {
            require_confirm(options, "residence create")?;
            let kind_code = options
                .owner_kind
                .as_deref()
                .ok_or_else(|| CliError::usage("--owner-kind human|agent is required"))?;
            let owner_kind = MailboxOwnerKind::parse(kind_code)
                .ok_or_else(|| CliError::usage("--owner-kind must be human or agent"))?;
            let record = service
                .create_resident(
                    CreateResidentRequest {
                        owner_kind,
                        owner_id: options
                            .owner_id
                            .clone()
                            .ok_or_else(|| CliError::usage("--owner-id is required"))?,
                        display_name: options
                            .display_name
                            .clone()
                            .ok_or_else(|| CliError::usage("--display-name is required"))?,
                        room_name: options.room_name.clone(),
                        storage_quota_bytes: options.quota_bytes,
                        create_default_folders: !options.no_default_folders,
                    },
                    now,
                )
                .map_err(map_residence_error)?;
            Ok(json!({"ok": true, "data": record}))
        }
        "list" => {
            let records = service.list_residents().map_err(map_residence_error)?;
            Ok(json!({
                "ok": true,
                "schema_version": RESIDENCE_SCHEMA_VERSION,
                "residents": records
            }))
        }
        "show" => {
            let resident_id = positional(options, 0, "resident_id")?;
            let view = service
                .own_view(&resident_id, now)
                .map_err(map_residence_error)?;
            service
                .record_owner_access(&resident_id, "show", now)
                .map_err(map_residence_error)?;
            let audit = service
                .audit_events(&resident_id, 20)
                .map_err(map_residence_error)?;
            Ok(json!({
                "ok": true,
                "administrative_view": true,
                "administrative_note": "Local owner administration/recovery view; access is recorded under the owner identity. Local privacy is not cryptographic protection against a machine administrator.",
                "data": view,
                "audit_events": audit
            }))
        }
        "rename" => {
            require_confirm(options, "residence rename")?;
            let resident_id = positional(options, 0, "resident_id")?;
            let display_name = options
                .display_name
                .clone()
                .ok_or_else(|| CliError::usage("--display-name is required"))?;
            let record = service
                .rename_resident(&resident_id, &display_name, now)
                .map_err(map_residence_error)?;
            Ok(json!({"ok": true, "data": record}))
        }
        "set-room" => {
            require_confirm(options, "residence set-room")?;
            let resident_id = positional(options, 0, "resident_id")?;
            let record = service
                .update_room(
                    &resident_id,
                    RoomUpdateRequest {
                        room_name: options.room_name.clone(),
                        description: options.description.clone(),
                        avatar_text: options.avatar_text.clone(),
                        expected_revision: options.expected_revision,
                    },
                    now,
                )
                .map_err(map_residence_error)?;
            Ok(json!({"ok": true, "data": record}))
        }
        "set-preferences" => {
            require_confirm(options, "residence set-preferences")?;
            let resident_id = positional(options, 0, "resident_id")?;
            let preferences = parse_preferences(options)?;
            let record = service
                .set_preferences(&resident_id, preferences, options.expected_revision, now)
                .map_err(map_residence_error)?;
            Ok(json!({"ok": true, "data": record}))
        }
        "set-door" => {
            require_confirm(options, "residence set-door")?;
            let resident_id = positional(options, 0, "resident_id")?;
            let state_code = options
                .state
                .as_deref()
                .ok_or_else(|| CliError::usage("--state closed|invitations_welcome|open_to_selected|open_to_household is required"))?;
            let state = DoorState::parse(state_code)
                .ok_or_else(|| CliError::usage(format!("unknown door state `{state_code}`")))?;
            let record = service
                .set_door(
                    &resident_id,
                    DoorSettings {
                        state,
                        selected_resident_ids: options.selected.clone(),
                    },
                    options.expected_revision,
                    now,
                )
                .map_err(map_residence_error)?;
            Ok(json!({"ok": true, "data": record}))
        }
        "set-window" => {
            require_confirm(options, "residence set-window")?;
            let resident_id = positional(options, 0, "resident_id")?;
            let state_code = options
                .state
                .as_deref()
                .ok_or_else(|| CliError::usage("--state closed|selected|household is required"))?;
            let audience = WindowAudience::parse(state_code)
                .ok_or_else(|| CliError::usage(format!("unknown window state `{state_code}`")))?;
            let record = service
                .set_window(
                    &resident_id,
                    WindowUpdate {
                        audience,
                        selected_resident_ids: options.selected.clone(),
                        note: options.note.clone(),
                        expires_at: options.expires_at,
                        durability: if options.durable {
                            WindowDurability::Durable
                        } else {
                            WindowDurability::Transient
                        },
                        expected_revision: options.expected_revision,
                    },
                    now,
                )
                .map_err(map_residence_error)?;
            Ok(json!({"ok": true, "data": record}))
        }
        "set-sign" => {
            require_confirm(options, "residence set-sign")?;
            let resident_id = positional(options, 0, "resident_id")?;
            let alignment = match options.alignment.as_deref() {
                Some(code) => Some(
                    SignAlignment::parse(code)
                        .ok_or_else(|| CliError::usage(format!("unknown alignment `{code}`")))?,
                ),
                None => None,
            };
            let visibility = match options.visibility.as_deref() {
                Some(code) => SignVisibility::parse(code)
                    .ok_or_else(|| CliError::usage(format!("unknown visibility `{code}`")))?,
                None => SignVisibility::Private,
            };
            let record = service
                .set_sign(
                    &resident_id,
                    SetSignRequest {
                        text: options.text.clone(),
                        images: options.images.clone(),
                        text_color: options.text_color.clone(),
                        background_color: options.background_color.clone(),
                        alignment,
                        visibility,
                        selected_resident_ids: options.selected.clone(),
                        expires_at: options.expires_at,
                        expected_revision: options.expected_revision,
                    },
                    now,
                )
                .map_err(map_residence_error)?;
            Ok(json!({"ok": true, "data": record}))
        }
        "clear-sign" => {
            require_confirm(options, "residence clear-sign")?;
            let resident_id = positional(options, 0, "resident_id")?;
            let record = service
                .clear_sign(&resident_id, options.expected_revision, now)
                .map_err(map_residence_error)?;
            Ok(json!({"ok": true, "data": record}))
        }
        "enable" | "disable" => {
            require_confirm(options, "residence state change")?;
            let resident_id = positional(options, 0, "resident_id")?;
            let state = if command == "enable" {
                ResidentState::Active
            } else {
                ResidentState::Disabled
            };
            let record = service
                .set_resident_state(&resident_id, state, now)
                .map_err(map_residence_error)?;
            Ok(json!({"ok": true, "data": record}))
        }
        "remove" => {
            let resident_id = positional(options, 0, "resident_id")?;
            let receipt = service
                .remove_resident(
                    &resident_id,
                    options.confirm,
                    options.remove_personal_files,
                    now,
                )
                .map_err(map_residence_error)?;
            Ok(json!({"ok": true, "data": receipt}))
        }
        "set-quota" => {
            require_confirm(options, "residence set-quota")?;
            let resident_id = positional(options, 0, "resident_id")?;
            let quota = options
                .quota_bytes
                .ok_or_else(|| CliError::usage("--quota-bytes is required"))?;
            let record = service
                .set_storage_quota(&resident_id, quota, now)
                .map_err(map_residence_error)?;
            Ok(json!({"ok": true, "data": record}))
        }
        "storage-status" => {
            let resident_id = positional(options, 0, "resident_id")?;
            let status = service
                .storage_status(&resident_id)
                .map_err(map_residence_error)?;
            Ok(json!({"ok": true, "data": status}))
        }
        "storage-list" => {
            let resident_id = positional(options, 0, "resident_id")?;
            let listing = service
                .storage_list(&resident_id, options.path.as_deref())
                .map_err(map_residence_error)?;
            Ok(json!({"ok": true, "data": listing}))
        }
        "storage-mkdir" => {
            require_confirm(options, "residence storage-mkdir")?;
            let resident_id = positional(options, 0, "resident_id")?;
            let path = match &options.path {
                Some(path) => path.clone(),
                None => positional(options, 1, "path")?,
            };
            let receipt = service
                .storage_mkdir(&resident_id, &path, now)
                .map_err(map_residence_error)?;
            Ok(json!({"ok": true, "data": receipt}))
        }
        "storage-read" => {
            let resident_id = positional(options, 0, "resident_id")?;
            let path = match &options.path {
                Some(path) => path.clone(),
                None => positional(options, 1, "path")?,
            };
            let value = service
                .storage_read_text(&resident_id, &path)
                .map_err(map_residence_error)?;
            Ok(json!({"ok": true, "data": value}))
        }
        "storage-write" => {
            require_confirm(options, "residence storage-write")?;
            let resident_id = positional(options, 0, "resident_id")?;
            let path = match &options.path {
                Some(path) => path.clone(),
                None => positional(options, 1, "path")?,
            };
            let content = options
                .content
                .clone()
                .ok_or_else(|| CliError::usage("--content is required"))?;
            let encoding = if options.base64 {
                StorageContentEncoding::Base64
            } else {
                StorageContentEncoding::Utf8
            };
            let receipt = service
                .storage_write_encoded(&resident_id, &path, &content, encoding, now)
                .map_err(map_residence_error)?;
            Ok(json!({"ok": true, "data": receipt}))
        }
        "storage-delete" => {
            let resident_id = positional(options, 0, "resident_id")?;
            let path = match &options.path {
                Some(path) => path.clone(),
                None => positional(options, 1, "path")?,
            };
            let receipt = service
                .storage_delete(&resident_id, &path, options.confirm, now)
                .map_err(map_residence_error)?;
            Ok(json!({"ok": true, "data": receipt}))
        }
        "household" => {
            let view = service
                .household_view(options.viewer.as_deref(), now)
                .map_err(map_residence_error)?;
            if let Some(viewer) = &options.viewer {
                let _ = service.record_owner_access(viewer, "household", now);
            }
            Ok(json!({"ok": true, "data": view}))
        }
        "audit" => {
            let resident_id = positional(options, 0, "resident_id")?;
            service
                .record_owner_access(&resident_id, "audit", now)
                .map_err(map_residence_error)?;
            let events = service
                .audit_events(&resident_id, options.limit.unwrap_or(50))
                .map_err(map_residence_error)?;
            Ok(json!({"ok": true, "events": events}))
        }
        other => Err(CliError::usage(format!(
            "unknown residence subcommand `{other}`; run `rcommander residence help`"
        ))),
    }
}
