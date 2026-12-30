//! Headless owner/CLI surface for durable personal mailboxes (Milestone 2E.9).
//!
//! Opens the profile-bound session database directly; never boots the GUI, never starts
//! inference and never contacts an external mail service. Read-only commands are passive; every
//! state change requires `--confirm`. External agents manage only their own mailbox through the
//! stdio MCP adapter (`rc_mailbox`); this CLI is the local owner's management and correspondence
//! surface inside one profile.

use rc_core::config::config_dir;
use rc_runtime::external_sessions::ExternalSessionService;
use rc_runtime::household::HouseholdRuntime;
use rc_runtime::mailbox::{
    CreateMailboxRequest, MAILBOX_SCHEMA_VERSION, MailboxDraftRequest, MailboxFolder,
    MailboxListQuery, MailboxOwnerKind, MailboxPreferencesUpdate, MailboxPriority,
    MailboxReference, MailboxReferenceKind, MailboxSendRequest, MailboxService, MailboxSort,
    MailboxState,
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

#[derive(Default)]
struct Options {
    json: bool,
    confirm: bool,
    include_bodies: bool,
    include_trash: bool,
    unread: bool,
    starred: bool,
    unstarred: bool,
    muted: bool,
    unmuted: bool,
    owner_kind: Option<String>,
    owner_id: Option<String>,
    display_name: Option<String>,
    local: Option<String>,
    aliases: Vec<String>,
    capacity_bytes: Option<u64>,
    from: Option<String>,
    to: Vec<String>,
    cc: Vec<String>,
    bcc: Vec<String>,
    subject: Option<String>,
    body: Option<String>,
    language: Option<String>,
    priority: Option<String>,
    labels: Vec<String>,
    references: Vec<String>,
    folder: Option<String>,
    message: Option<String>,
    thread_id: Option<String>,
    draft_id: Option<String>,
    query: Option<String>,
    since: Option<i64>,
    cursor: Option<usize>,
    limit: Option<usize>,
    sort: Option<String>,
    label_filter: Option<String>,
    idempotency_key: Option<String>,
    reply_all: bool,
    notifications: Option<String>,
    summary: Option<String>,
    quiet_hours: Option<String>,
    muted_threads: Vec<String>,
    clear_muted: bool,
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
            "--include-bodies" => options.include_bodies = true,
            "--include-trash" => options.include_trash = true,
            "--unread" => options.unread = true,
            "--starred" => options.starred = true,
            "--unstarred" => options.unstarred = true,
            "--muted" => options.muted = true,
            "--unmuted" => options.unmuted = true,
            "--reply-all" => options.reply_all = true,
            "--clear-muted" => options.clear_muted = true,
            "--owner-kind" => {
                options.owner_kind = Some(take_value(args, &mut index, "--owner-kind")?)
            }
            "--owner-id" => options.owner_id = Some(take_value(args, &mut index, "--owner-id")?),
            "--display-name" => {
                options.display_name = Some(take_value(args, &mut index, "--display-name")?)
            }
            "--local" => options.local = Some(take_value(args, &mut index, "--local")?),
            "--alias" => options
                .aliases
                .push(take_value(args, &mut index, "--alias")?),
            "--capacity-bytes" => {
                let value = take_value(args, &mut index, "--capacity-bytes")?;
                options.capacity_bytes = Some(value.parse::<u64>().map_err(|_| {
                    CliError::usage("--capacity-bytes expects a non-negative integer")
                })?);
            }
            "--from" => options.from = Some(take_value(args, &mut index, "--from")?),
            "--to" => options.to.push(take_value(args, &mut index, "--to")?),
            "--cc" => options.cc.push(take_value(args, &mut index, "--cc")?),
            "--bcc" => options.bcc.push(take_value(args, &mut index, "--bcc")?),
            "--subject" => options.subject = Some(take_value(args, &mut index, "--subject")?),
            "--body" => options.body = Some(take_value(args, &mut index, "--body")?),
            "--language" => options.language = Some(take_value(args, &mut index, "--language")?),
            "--priority" => options.priority = Some(take_value(args, &mut index, "--priority")?),
            "--label" => options
                .labels
                .push(take_value(args, &mut index, "--label")?),
            "--ref" => options
                .references
                .push(take_value(args, &mut index, "--ref")?),
            "--folder" => options.folder = Some(take_value(args, &mut index, "--folder")?),
            "--message" => options.message = Some(take_value(args, &mut index, "--message")?),
            "--thread-id" => options.thread_id = Some(take_value(args, &mut index, "--thread-id")?),
            "--draft-id" => options.draft_id = Some(take_value(args, &mut index, "--draft-id")?),
            "--query" => options.query = Some(take_value(args, &mut index, "--query")?),
            "--since" => {
                let value = take_value(args, &mut index, "--since")?;
                options.since = Some(
                    value
                        .parse::<i64>()
                        .map_err(|_| CliError::usage("--since expects a unix timestamp"))?,
                );
            }
            "--cursor" => {
                let value = take_value(args, &mut index, "--cursor")?;
                options.cursor = Some(
                    value
                        .parse::<usize>()
                        .map_err(|_| CliError::usage("--cursor expects a non-negative integer"))?,
                );
            }
            "--limit" => {
                let value = take_value(args, &mut index, "--limit")?;
                options.limit = Some(
                    value
                        .parse::<usize>()
                        .map_err(|_| CliError::usage("--limit expects an integer"))?,
                );
            }
            "--sort" => options.sort = Some(take_value(args, &mut index, "--sort")?),
            "--label-filter" => {
                options.label_filter = Some(take_value(args, &mut index, "--label-filter")?)
            }
            "--idempotency-key" => {
                options.idempotency_key = Some(take_value(args, &mut index, "--idempotency-key")?)
            }
            "--notifications" => {
                options.notifications = Some(take_value(args, &mut index, "--notifications")?)
            }
            "--summary" => options.summary = Some(take_value(args, &mut index, "--summary")?),
            "--quiet-hours" => {
                options.quiet_hours = Some(take_value(args, &mut index, "--quiet-hours")?)
            }
            "--mute-thread" => {
                options
                    .muted_threads
                    .push(take_value(args, &mut index, "--mute-thread")?)
            }
            other if other.starts_with("--") => {
                return Err(CliError::usage(format!("unknown option `{other}`")));
            }
            value => options.positional.push(value.to_string()),
        }
        index += 1;
    }
    Ok(options)
}

fn parse_priority(value: Option<&str>) -> Result<Option<MailboxPriority>, CliError> {
    match value {
        None => Ok(None),
        Some(code) => MailboxPriority::parse(code)
            .map(Some)
            .ok_or_else(|| CliError::usage(format!("unknown --priority `{code}`"))),
    }
}

fn parse_references(values: &[String]) -> Result<Vec<MailboxReference>, CliError> {
    let mut references = Vec::new();
    for value in values {
        let (kind, id) = value.split_once(':').ok_or_else(|| {
            CliError::usage("--ref expects KIND:ID, e.g. consultation_series:series:abc")
        })?;
        let kind = MailboxReferenceKind::parse(kind)
            .ok_or_else(|| CliError::usage(format!("unknown reference kind `{kind}`")))?;
        references.push(MailboxReference {
            kind,
            id: id.to_string(),
            label: None,
        });
    }
    Ok(references)
}

fn bool_switch(value: Option<&str>, label: &str) -> Result<Option<bool>, CliError> {
    match value {
        None => Ok(None),
        Some(raw) => match raw.to_ascii_lowercase().as_str() {
            "on" | "true" | "yes" => Ok(Some(true)),
            "off" | "false" | "no" => Ok(Some(false)),
            _ => Err(CliError::usage(format!("{label} expects on or off"))),
        },
    }
}

fn require_confirm(options: &Options, action: &str) -> Result<(), CliError> {
    if options.confirm {
        Ok(())
    } else {
        Err(CliError::usage(format!(
            "{action} changes durable mailbox state and requires --confirm"
        )))
    }
}

fn open_service() -> Result<(HouseholdRuntime, ExternalSessionService, MailboxService), CliError> {
    let config_dir = config_dir();
    let (store, profile_id) = crate::household_runtime::open_host_store(&config_dir)
        .map_err(|error| CliError::failed(error.code(), error.message()))?;
    let external = crate::household_runtime::host_external(&store, &config_dir, &profile_id);
    let runtime = crate::household_runtime::resolve_runtime(&config_dir, &store, false)
        .map_err(|error| CliError::failed(error.code(), error.message()))?;
    let service = runtime.mailbox_service(&external);
    Ok((runtime, external, service))
}

fn map_mailbox_error(error: rc_runtime::mailbox::MailboxError) -> CliError {
    CliError::failed(error.code(), error.message())
}

fn emit(value: Value, json_output: bool) -> i32 {
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into())
        );
    } else if let Some(message) = value.get("message").and_then(Value::as_str) {
        println!("{message}");
    } else if let Some(message_id) = value.get("message_id").and_then(Value::as_str) {
        println!(
            "message {message_id} thread {}",
            value
                .get("thread_id")
                .and_then(Value::as_str)
                .unwrap_or("?")
        );
    } else if let Some(mailbox) = value.get("mailbox").and_then(Value::as_object) {
        println!(
            "mailbox {} <{}>",
            mailbox
                .get("display_name")
                .and_then(Value::as_str)
                .unwrap_or("?"),
            mailbox
                .get("address")
                .and_then(Value::as_str)
                .unwrap_or("?")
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
        eprintln!("mailbox: {}: {}", error.code, error.message);
    }
    error.exit
}

fn mailbox_arg(options: &Options, index: usize, label: &str) -> Result<String, CliError> {
    options
        .positional
        .get(index)
        .cloned()
        .ok_or_else(|| CliError::usage(format!("missing {label}")))
}

pub fn run(args: &[String]) -> Option<i32> {
    if args.first().map(String::as_str) != Some("mailbox") {
        return None;
    }
    let rest = &args[1..];
    let command = rest.first().map(String::as_str).unwrap_or("help");
    let mut options = match parse(&rest[1..]) {
        Ok(options) => options,
        Err(error) => return Some(print_error(&error, false)),
    };
    let json_output = options.json;
    if matches!(command, "help" | "--help" | "-h") {
        println!(
            "usage: rcommander mailbox create|list|show|set-capacity|enable|disable|folders|storage|status|list-messages|read|thread|send|reply|forward|save-draft|discard-draft|mark-read|mark-unread|flag|move|archive|trash|restore|delete|preferences|export ... [--json] [--confirm]"
        );
        return Some(EXIT_OK);
    }
    let (runtime, _external, service) = match open_service() {
        Ok(service) => service,
        Err(error) => return Some(print_error(&error, json_output)),
    };
    let result = execute(&service, command, &mut options);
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
            | "folders"
            | "storage"
            | "status"
            | "list-messages"
            | "read"
            | "thread"
            | "export"
    )
}

fn execute(
    service: &MailboxService,
    command: &str,
    options: &mut Options,
) -> Result<Value, CliError> {
    let now = chrono::Local::now().timestamp();
    match command {
        "create" => {
            require_confirm(options, "mailbox create")?;
            let kind_code = options
                .owner_kind
                .as_deref()
                .ok_or_else(|| CliError::usage("--owner-kind human|agent is required"))?;
            let owner_kind = MailboxOwnerKind::parse(kind_code)
                .ok_or_else(|| CliError::usage("--owner-kind must be human or agent"))?;
            let request = CreateMailboxRequest {
                owner_kind,
                owner_id: options
                    .owner_id
                    .clone()
                    .ok_or_else(|| CliError::usage("--owner-id is required"))?,
                display_name: options
                    .display_name
                    .clone()
                    .ok_or_else(|| CliError::usage("--display-name is required"))?,
                local_part: options.local.clone(),
                aliases: options.aliases.clone(),
                capacity_bytes: options.capacity_bytes,
            };
            let record = service
                .create_mailbox(request, now)
                .map_err(map_mailbox_error)?;
            Ok(json!({"ok": true, "data": record}))
        }
        "list" => {
            let records = service.list_mailboxes().map_err(map_mailbox_error)?;
            Ok(json!({"ok": true, "schema_version": MAILBOX_SCHEMA_VERSION, "mailboxes": records}))
        }
        "show" => {
            let mailbox_id = mailbox_arg(options, 0, "mailbox_id")?;
            let record = service.mailbox(&mailbox_id).map_err(map_mailbox_error)?;
            Ok(json!({"ok": true, "data": record}))
        }
        "set-capacity" => {
            require_confirm(options, "mailbox set-capacity")?;
            let mailbox_id = mailbox_arg(options, 0, "mailbox_id")?;
            let capacity = options
                .capacity_bytes
                .ok_or_else(|| CliError::usage("--capacity-bytes is required"))?;
            let record = service
                .set_capacity(&mailbox_id, capacity, now)
                .map_err(map_mailbox_error)?;
            Ok(json!({"ok": true, "data": record}))
        }
        "enable" | "disable" => {
            require_confirm(options, "mailbox state change")?;
            let mailbox_id = mailbox_arg(options, 0, "mailbox_id")?;
            let state = if command == "enable" {
                MailboxState::Active
            } else {
                MailboxState::Disabled
            };
            let record = service
                .set_state(&mailbox_id, state, now)
                .map_err(map_mailbox_error)?;
            Ok(json!({"ok": true, "data": record}))
        }
        "folders" => {
            let mailbox_id = mailbox_arg(options, 0, "mailbox_id")?;
            let folders = service.folders(&mailbox_id).map_err(map_mailbox_error)?;
            Ok(json!({"ok": true, "folders": folders}))
        }
        "storage" => {
            let mailbox_id = mailbox_arg(options, 0, "mailbox_id")?;
            let storage = service.storage(&mailbox_id).map_err(map_mailbox_error)?;
            Ok(json!({"ok": true, "data": storage}))
        }
        "status" => {
            let mailbox_id = mailbox_arg(options, 0, "mailbox_id")?;
            let status = service
                .status(&mailbox_id, options.since)
                .map_err(map_mailbox_error)?;
            Ok(json!({"ok": true, "data": status}))
        }
        "export" => {
            let mailbox_id = mailbox_arg(options, 0, "mailbox_id")?;
            service
                .export_mailbox(&mailbox_id)
                .map_err(map_mailbox_error)
        }
        "list-messages" => {
            let mailbox_id = mailbox_arg(options, 0, "mailbox_id")?;
            let folder = match options.folder.as_deref() {
                Some(code) => Some(
                    MailboxFolder::parse(code)
                        .ok_or_else(|| CliError::usage(format!("unknown --folder `{code}`")))?,
                ),
                None => None,
            };
            let sort = match options.sort.as_deref() {
                Some(code) => MailboxSort::parse(code)
                    .ok_or_else(|| CliError::usage(format!("unknown --sort `{code}`")))?,
                None => MailboxSort::Newest,
            };
            let query = MailboxListQuery {
                folder,
                unread_only: options.unread,
                starred_only: options.starred,
                label: options.label_filter.clone(),
                search: options.query.clone(),
                since: options.since,
                include_trash: options.include_trash,
                sort,
                cursor: options.cursor.unwrap_or(0),
                limit: options.limit.unwrap_or(20),
            };
            let page = service
                .list_messages(&mailbox_id, query)
                .map_err(map_mailbox_error)?;
            Ok(serde_json::to_value(page).unwrap_or_else(|_| json!({})))
        }
        "read" => {
            let mailbox_id = mailbox_arg(options, 0, "mailbox_id")?;
            if let Some(draft_id) = options.draft_id.clone() {
                service
                    .read_draft(&mailbox_id, &draft_id)
                    .map_err(map_mailbox_error)
            } else {
                let message_id = mailbox_arg(options, 1, "message_id")?;
                service
                    .read_message(&mailbox_id, &message_id)
                    .map_err(map_mailbox_error)
            }
        }
        "thread" => {
            let mailbox_id = mailbox_arg(options, 0, "mailbox_id")?;
            let thread_id = mailbox_arg(options, 1, "thread_id")?;
            let view = service
                .read_thread(
                    &mailbox_id,
                    &thread_id,
                    options.include_bodies,
                    options.cursor.unwrap_or(0),
                    options.limit.unwrap_or(20),
                )
                .map_err(map_mailbox_error)?;
            Ok(serde_json::to_value(view).unwrap_or_else(|_| json!({})))
        }
        "send" => {
            require_confirm(options, "mailbox send")?;
            let sender = options
                .from
                .clone()
                .ok_or_else(|| CliError::usage("--from mailbox_id is required"))?;
            let request = MailboxSendRequest {
                to: options.to.clone(),
                cc: options.cc.clone(),
                bcc: options.bcc.clone(),
                subject: options.subject.clone().unwrap_or_default(),
                body: options.body.clone().unwrap_or_default(),
                language: options.language.clone(),
                priority: parse_priority(options.priority.as_deref())?,
                labels: options.labels.clone(),
                references: parse_references(&options.references)?,
                attachments: Vec::new(),
                thread_id: options.thread_id.clone(),
                reply_to_message_id: None,
                reply_all: false,
                forward_of_message_id: None,
                draft_id: options.draft_id.clone(),
                idempotency_key: options
                    .idempotency_key
                    .clone()
                    .ok_or_else(|| CliError::usage("--idempotency-key is required"))?,
            };
            service
                .send_message(&sender, request, now)
                .map_err(map_mailbox_error)
        }
        "reply" | "forward" => {
            require_confirm(options, "mailbox correspondence")?;
            let sender = options
                .from
                .clone()
                .ok_or_else(|| CliError::usage("--from mailbox_id is required"))?;
            let original = options
                .message
                .clone()
                .or_else(|| options.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("--message message_id is required"))?;
            let request = MailboxSendRequest {
                to: options.to.clone(),
                cc: options.cc.clone(),
                bcc: options.bcc.clone(),
                subject: options.subject.clone().unwrap_or_default(),
                body: options.body.clone().unwrap_or_default(),
                language: options.language.clone(),
                priority: parse_priority(options.priority.as_deref())?,
                labels: options.labels.clone(),
                references: parse_references(&options.references)?,
                attachments: Vec::new(),
                thread_id: options.thread_id.clone(),
                reply_to_message_id: if command == "reply" {
                    Some(original.clone())
                } else {
                    None
                },
                reply_all: command == "reply" && options.reply_all,
                forward_of_message_id: if command == "forward" {
                    Some(original)
                } else {
                    None
                },
                draft_id: options.draft_id.clone(),
                idempotency_key: options
                    .idempotency_key
                    .clone()
                    .ok_or_else(|| CliError::usage("--idempotency-key is required"))?,
            };
            service
                .send_message(&sender, request, now)
                .map_err(map_mailbox_error)
        }
        "save-draft" => {
            require_confirm(options, "mailbox save-draft")?;
            let sender = options
                .from
                .clone()
                .ok_or_else(|| CliError::usage("--from mailbox_id is required"))?;
            let request = MailboxDraftRequest {
                to: options.to.clone(),
                cc: options.cc.clone(),
                bcc: options.bcc.clone(),
                subject: options.subject.clone().unwrap_or_default(),
                body: options.body.clone().unwrap_or_default(),
                language: options.language.clone(),
                priority: parse_priority(options.priority.as_deref())?,
                labels: options.labels.clone(),
                references: parse_references(&options.references)?,
                attachments: Vec::new(),
                thread_id: options.thread_id.clone(),
                reply_to_message_id: None,
                forward_of_message_id: None,
                draft_id: options.draft_id.clone(),
                idempotency_key: options.idempotency_key.clone(),
            };
            service
                .save_draft(&sender, request, now)
                .map_err(map_mailbox_error)
        }
        "discard-draft" => {
            require_confirm(options, "mailbox discard-draft")?;
            let sender = options
                .from
                .clone()
                .ok_or_else(|| CliError::usage("--from mailbox_id is required"))?;
            let draft_id = options
                .draft_id
                .clone()
                .ok_or_else(|| CliError::usage("--draft-id is required"))?;
            service
                .discard_draft(&sender, &draft_id, true, now)
                .map_err(map_mailbox_error)
        }
        "mark-read" | "mark-unread" => {
            require_confirm(options, "mailbox read state")?;
            let mailbox_id = mailbox_arg(options, 0, "mailbox_id")?;
            let message_id = mailbox_arg(options, 1, "message_id")?;
            service
                .mark_read(&mailbox_id, &message_id, command == "mark-read", now)
                .map_err(map_mailbox_error)
        }
        "flag" => {
            require_confirm(options, "mailbox flag")?;
            let mailbox_id = mailbox_arg(options, 0, "mailbox_id")?;
            let message_id = mailbox_arg(options, 1, "message_id")?;
            let starred = if options.unstarred {
                Some(false)
            } else if options.starred {
                Some(true)
            } else {
                None
            };
            let muted = if options.unmuted {
                Some(false)
            } else if options.muted {
                Some(true)
            } else {
                None
            };
            let labels = if options.labels.is_empty() {
                None
            } else {
                Some(options.labels.clone())
            };
            service
                .flag_message(&mailbox_id, &message_id, starred, labels, muted, now)
                .map_err(map_mailbox_error)
        }
        "move" => {
            require_confirm(options, "mailbox move")?;
            let mailbox_id = mailbox_arg(options, 0, "mailbox_id")?;
            let message_id = mailbox_arg(options, 1, "message_id")?;
            let folder_code = options
                .folder
                .as_deref()
                .ok_or_else(|| CliError::usage("--folder inbox|archive|trash is required"))?;
            let folder = MailboxFolder::parse(folder_code)
                .ok_or_else(|| CliError::usage(format!("unknown --folder `{folder_code}`")))?;
            service
                .move_message(&mailbox_id, &message_id, folder, now)
                .map_err(map_mailbox_error)
        }
        "archive" | "trash" | "restore" | "delete" => {
            require_confirm(options, "mailbox folder action")?;
            let mailbox_id = mailbox_arg(options, 0, "mailbox_id")?;
            let message_id = mailbox_arg(options, 1, "message_id")?;
            let result = match command {
                "archive" => service.archive_message(&mailbox_id, &message_id, now),
                "trash" => service.trash_message(&mailbox_id, &message_id, now),
                "restore" => service.restore_message(&mailbox_id, &message_id, now),
                _ => service.delete_message(&mailbox_id, &message_id, true, now),
            };
            result.map_err(map_mailbox_error)
        }
        "preferences" => {
            let mailbox_id = mailbox_arg(options, 0, "mailbox_id")?;
            let notifications = bool_switch(options.notifications.as_deref(), "--notifications")?;
            let summary = bool_switch(options.summary.as_deref(), "--summary")?;
            let changing = notifications.is_some()
                || summary.is_some()
                || options.quiet_hours.is_some()
                || !options.muted_threads.is_empty()
                || options.clear_muted;
            if changing {
                require_confirm(options, "mailbox preferences")?;
                let muted_thread_ids = if options.clear_muted {
                    Some(Vec::new())
                } else if !options.muted_threads.is_empty() {
                    Some(options.muted_threads.clone())
                } else {
                    None
                };
                let update = MailboxPreferencesUpdate {
                    notifications_enabled: notifications,
                    summary_enabled: summary,
                    muted_thread_ids,
                    quiet_hours: options.quiet_hours.clone(),
                };
                let record = service
                    .update_preferences(&mailbox_id, update, now)
                    .map_err(map_mailbox_error)?;
                Ok(json!({"ok": true, "data": record}))
            } else {
                let record = service
                    .preferences(&mailbox_id)
                    .map_err(map_mailbox_error)?;
                Ok(json!({"ok": true, "data": record}))
            }
        }
        other => Err(CliError::usage(format!(
            "unknown mailbox subcommand `{other}`; run `rcommander mailbox help`"
        ))),
    }
}
