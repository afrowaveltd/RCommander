//! Owner CLI for AM.5/AM.6 personal memory, Personal Chronicle and Memory Album.
//!
//! Every command operates on the active household (including 2E.11 portable storage) and requires
//! `--resident <res_id>` for the personal namespace. Mutating commands require `--confirm` and
//! trigger the throttled automatic household snapshot tick after success. `--as-owner` records an
//! explicit owner correction in the owner's voice instead of the resident's. No command exposes
//! raw SQL or database credentials.

use crate::household_runtime;
use rc_core::config::config_dir;
use rc_runtime::memory::{
    AddAlbumItemRequest, AlbumItemKind, CreateAlbumRequest, CreateShareRequest, JournalRequest,
    MemoryAlbumOrder, MemoryAuthor, MemoryDraft, MemoryExportFormat, MemoryKind,
    MemoryLinkRelation, MemoryNature, MemoryOfferStatus, MemoryProvenance, MemoryScope,
    MemorySearchQuery, MemoryShareScope, MemorySourceRef, OfferRequest, SqliteMemoryService,
    UpdateAlbumRequest,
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
    fn failed(code: &str, message: &str) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            exit: EXIT_FAILED,
        }
    }
}

impl From<rc_runtime::memory::MemoryError> for CliError {
    fn from(error: rc_runtime::memory::MemoryError) -> Self {
        Self::failed(error.code(), error.message())
    }
}

#[derive(Default)]
struct Options {
    json: bool,
    confirm: bool,
    as_owner: bool,
    include_history: bool,
    resident: Option<String>,
    text: Option<String>,
    title: Option<String>,
    body: Option<String>,
    kind: Option<String>,
    nature: Option<String>,
    order: Option<String>,
    relation: Option<String>,
    note: Option<String>,
    description: Option<String>,
    reason: Option<String>,
    memory_id: Option<String>,
    offer_id: Option<String>,
    album_id: Option<String>,
    share_id: Option<String>,
    recipient: Option<String>,
    scope: Option<String>,
    scope_id: Option<String>,
    fragment: Option<String>,
    format: Option<String>,
    model: Option<String>,
    provider: Option<String>,
    session_ref: Option<String>,
    item_json: Option<String>,
    annotation: Option<String>,
    source_refs: Option<String>,
    tags: Vec<String>,
    item_ids: Vec<String>,
    event_time: Option<i64>,
    expires_at: Option<i64>,
    expected_revision: Option<u64>,
    version: Option<u32>,
    position: Option<usize>,
    limit: Option<usize>,
    offset: Option<usize>,
    event_after: Option<i64>,
    event_before: Option<i64>,
    status: Option<String>,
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
        let mut value = |label: &str| take_value(args, &mut index, label);
        match argument.as_str() {
            "--json" => options.json = true,
            "--confirm" => options.confirm = true,
            "--as-owner" => options.as_owner = true,
            "--include-history" => options.include_history = true,
            "--resident" => options.resident = Some(value("--resident")?),
            "--text" | "--query" => options.text = Some(value("--text")?),
            "--title" => options.title = Some(value("--title")?),
            "--body" | "--content" => options.body = Some(value("--body")?),
            "--kind" => options.kind = Some(value("--kind")?),
            "--nature" => options.nature = Some(value("--nature")?),
            "--order" => options.order = Some(value("--order")?),
            "--relation" => options.relation = Some(value("--relation")?),
            "--note" => options.note = Some(value("--note")?),
            "--description" => options.description = Some(value("--description")?),
            "--reason" => options.reason = Some(value("--reason")?),
            "--memory-id" | "--memory" => options.memory_id = Some(value("--memory-id")?),
            "--offer-id" | "--offer" => options.offer_id = Some(value("--offer-id")?),
            "--album-id" | "--album" => options.album_id = Some(value("--album-id")?),
            "--share-id" | "--share" => options.share_id = Some(value("--share-id")?),
            "--recipient" => options.recipient = Some(value("--recipient")?),
            "--scope" => options.scope = Some(value("--scope")?),
            "--scope-id" => options.scope_id = Some(value("--scope-id")?),
            "--fragment" => options.fragment = Some(value("--fragment")?),
            "--format" => options.format = Some(value("--format")?),
            "--model" => options.model = Some(value("--model")?),
            "--provider" => options.provider = Some(value("--provider")?),
            "--session-ref" => options.session_ref = Some(value("--session-ref")?),
            "--item-json" => options.item_json = Some(value("--item-json")?),
            "--annotation" => options.annotation = Some(value("--annotation")?),
            "--source-refs" => options.source_refs = Some(value("--source-refs")?),
            "--tag" => options.tags.push(value("--tag")?),
            "--item-id" => options.item_ids.push(value("--item-id")?),
            "--item-ids" => options.item_ids.extend(
                value("--item-ids")?
                    .split(',')
                    .filter(|item| !item.trim().is_empty())
                    .map(|item| item.trim().to_string()),
            ),
            "--event-time" => {
                options.event_time = Some(
                    value("--event-time")?
                        .parse()
                        .map_err(|_| CliError::usage("--event-time expects unix seconds"))?,
                )
            }
            "--expires-at" => {
                options.expires_at = Some(
                    value("--expires-at")?
                        .parse()
                        .map_err(|_| CliError::usage("--expires-at expects unix seconds"))?,
                )
            }
            "--expected-revision" => {
                options.expected_revision = Some(
                    value("--expected-revision")?
                        .parse()
                        .map_err(|_| CliError::usage("--expected-revision expects an integer"))?,
                )
            }
            "--version" => {
                options.version = Some(
                    value("--version")?
                        .parse()
                        .map_err(|_| CliError::usage("--version expects an integer"))?,
                )
            }
            "--position" => {
                options.position = Some(
                    value("--position")?
                        .parse()
                        .map_err(|_| CliError::usage("--position expects an integer"))?,
                )
            }
            "--limit" => {
                options.limit = Some(
                    value("--limit")?
                        .parse()
                        .map_err(|_| CliError::usage("--limit expects an integer"))?,
                )
            }
            "--offset" => {
                options.offset = Some(
                    value("--offset")?
                        .parse()
                        .map_err(|_| CliError::usage("--offset expects an integer"))?,
                )
            }
            "--event-after" => {
                options.event_after = Some(
                    value("--event-after")?
                        .parse()
                        .map_err(|_| CliError::usage("--event-after expects unix seconds"))?,
                )
            }
            "--event-before" => {
                options.event_before = Some(
                    value("--event-before")?
                        .parse()
                        .map_err(|_| CliError::usage("--event-before expects unix seconds"))?,
                )
            }
            "--status" => options.status = Some(value("--status")?),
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
            "{action} changes durable personal memory and requires --confirm"
        )))
    }
}

fn now() -> i64 {
    chrono::Local::now().timestamp()
}

fn emit(value: Value) -> i32 {
    println!(
        "{}",
        serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into())
    );
    EXIT_OK
}

fn print_error(error: &CliError, json_output: bool) -> i32 {
    if json_output {
        println!(
            "{}",
            json!({"ok": false, "error": {"code": error.code, "message": error.message}})
        );
    } else {
        eprintln!("memory: {}: {}", error.code, error.message);
    }
    error.exit
}

fn positional(options: &Options, index: usize, label: &str) -> Result<String, CliError> {
    options
        .positional
        .get(index)
        .cloned()
        .ok_or_else(|| CliError::usage(format!("missing {label}")))
}

fn required_resident(options: &Options) -> Result<String, CliError> {
    options
        .resident
        .clone()
        .ok_or_else(|| CliError::usage("--resident <res_id> is required"))
}

fn author(options: &Options, resident_id: &str) -> MemoryAuthor {
    if options.as_owner {
        MemoryAuthor::owner("owner")
    } else {
        MemoryAuthor::resident(resident_id)
    }
}

fn source_refs(options: &Options) -> Result<Vec<MemorySourceRef>, CliError> {
    match options.source_refs.as_deref() {
        None => Ok(Vec::new()),
        Some(raw) => serde_json::from_str(raw).map_err(|_| {
            CliError::usage("--source-refs expects a JSON array of source references")
        }),
    }
}

fn provenance(options: &Options) -> MemoryProvenance {
    MemoryProvenance {
        model: options.model.clone(),
        provider: options.provider.clone(),
        session_reference: options.session_ref.clone(),
    }
}

fn draft(options: &Options) -> Result<MemoryDraft, CliError> {
    let kind = match options.kind.as_deref() {
        Some(code) => MemoryKind::parse(code)
            .ok_or_else(|| CliError::usage(format!("unknown memory kind `{code}`")))?,
        None => MemoryKind::Memory,
    };
    let nature = match options.nature.as_deref() {
        Some(code) => MemoryNature::parse(code)
            .ok_or_else(|| CliError::usage(format!("unknown memory nature `{code}`")))?,
        None => MemoryNature::Interpretation,
    };
    Ok(MemoryDraft {
        kind,
        nature,
        title: options
            .title
            .clone()
            .ok_or_else(|| CliError::usage("--title is required"))?,
        body: options
            .body
            .clone()
            .ok_or_else(|| CliError::usage("--body is required"))?,
        tags: options.tags.clone(),
        event_time: options.event_time,
        source_refs: source_refs(options)?,
        provenance: provenance(options),
    })
}

fn offer_request(options: &Options) -> Result<OfferRequest, CliError> {
    let draft = draft(options)?;
    Ok(OfferRequest {
        kind: draft.kind,
        nature: draft.nature,
        title: draft.title,
        body: draft.body,
        tags: draft.tags,
        event_time: draft.event_time,
        source_refs: draft.source_refs,
        provenance: draft.provenance,
        reason: options
            .reason
            .clone()
            .ok_or_else(|| CliError::usage("--reason is required for an offer"))?,
    })
}

fn is_mutating(command: &str) -> bool {
    !matches!(
        command,
        "help"
            | "stats"
            | "status"
            | "search"
            | "list"
            | "show"
            | "history"
            | "links"
            | "offers"
            | "offer-list"
            | "backend-list"
            | "album-list"
            | "album-show"
            | "shares"
            | "share-list"
            | "share-received"
            | "share-read"
            | "export"
            | "time"
    )
}

pub fn run(args: &[String]) -> Option<i32> {
    if args.first().map(String::as_str) != Some("memory") {
        return None;
    }
    let rest = &args[1..];
    let flags = ["--json", "--confirm", "--as-owner", "--include-history"];
    let mut command: Option<String> = None;
    let mut option_tokens: Vec<String> = Vec::new();
    let mut index = 0;
    while index < rest.len() {
        let token = &rest[index];
        if token.starts_with("--") {
            option_tokens.push(token.clone());
            if !flags.contains(&token.as_str()) && index + 1 < rest.len() {
                index += 1;
                option_tokens.push(rest[index].clone());
            }
        } else if command.is_none() {
            command = Some(token.clone());
        } else {
            option_tokens.push(token.clone());
        }
        index += 1;
    }
    let command = command.unwrap_or_else(|| "help".to_string());
    let options = match parse(&option_tokens) {
        Ok(options) => options,
        Err(error) => return Some(print_error(&error, false)),
    };
    let command = command.as_str();
    let json_output = options.json;
    if matches!(command, "help" | "--help" | "-h") {
        println!(
            "usage: rcommander memory --resident <res_id> [--json] [--confirm] [--as-owner] <command>\n  stats|search|list|show <id>|history <id>|links|time [id]|export [--format json|md] [--include-history]\n  journal|create|revise <id>|correct <id>|retire <id>|link <from> <to>|backend-put <id>|backend-restore <id>|forget <id> --confirm\n  offer|offers|offer-edit <id>|offer-accept <id>|offer-decline <id>|offer-defer <id>\n  backend-list|album-list|album-create|album-show <id>|album-update <id>|album-add <id>|album-remove <id> <item>|album-reorder <id>\n  share-create|share-list|share-received|share-read <id>|share-revoke <id>"
        );
        return Some(EXIT_OK);
    }
    let profile_dir = config_dir();
    let (host_store, _profile_id) = match household_runtime::open_host_store(&profile_dir) {
        Ok(value) => value,
        Err(error) => {
            return Some(print_error(
                &CliError::failed(error.code(), error.message()),
                json_output,
            ));
        }
    };
    let runtime = match household_runtime::resolve_runtime(
        &profile_dir,
        &host_store,
        options.confirm && command == "recover",
    ) {
        Ok(runtime) => runtime,
        Err(error) => {
            return Some(print_error(
                &CliError::failed(error.code(), error.message()),
                json_output,
            ));
        }
    };
    let service: SqliteMemoryService = runtime.memory_service();
    let result = execute(&service, command, &options);
    if result.is_ok() && is_mutating(command) {
        let _ = rc_runtime::household::snapshot::automatic_tick(&runtime, &profile_dir, now());
    }
    match result {
        Ok(value) => Some(emit(value)),
        Err(error) => Some(print_error(&error, json_output)),
    }
}

fn execute(
    service: &SqliteMemoryService,
    command: &str,
    options: &Options,
) -> Result<Value, CliError> {
    let timestamp = now();
    let resident = required_resident(options)?;
    let actor = author(options, &resident);
    let expected = options.expected_revision;
    let result = match command {
        "stats" | "status" => service.stats(&resident).map(|v| json!(v))?,
        "search" | "list" => {
            let query = MemorySearchQuery {
                text: options.text.clone(),
                tags: options.tags.clone(),
                kind: match options.kind.as_deref() {
                    Some(code) => Some(
                        MemoryKind::parse(code)
                            .ok_or_else(|| CliError::usage(format!("unknown kind `{code}`")))?,
                    ),
                    None => None,
                },
                nature: match options.nature.as_deref() {
                    Some(code) => Some(
                        MemoryNature::parse(code)
                            .ok_or_else(|| CliError::usage(format!("unknown nature `{code}`")))?,
                    ),
                    None => None,
                },
                event_after: options.event_after,
                event_before: options.event_before,
                limit: options.limit,
                offset: options.offset,
            };
            json!(service.search_memories(&resident, &query)?)
        }
        "show" => {
            let memory_id =
                options
                    .memory_id
                    .clone()
                    .unwrap_or(positional(options, 0, "memory_id")?);
            json!(service.get_memory(&resident, &memory_id)?)
        }
        "history" => {
            let memory_id =
                options
                    .memory_id
                    .clone()
                    .unwrap_or(positional(options, 0, "memory_id")?);
            json!(service.list_versions(&resident, &memory_id)?)
        }
        "links" => json!(service.list_links(&resident)?),
        "journal" => {
            require_confirm(options, "memory journal")?;
            let draft = draft(options)?;
            let request = JournalRequest {
                title: draft.title,
                body: draft.body,
                tags: draft.tags,
                event_time: draft.event_time,
                source_refs: draft.source_refs,
                provenance: draft.provenance,
            };
            json!(service.record_journal(&resident, &actor, request, timestamp)?)
        }
        "create" => {
            require_confirm(options, "memory create")?;
            json!(service.create_memory(
                &resident,
                &actor,
                MemoryScope::Personal,
                draft(options)?,
                timestamp
            )?)
        }
        "revise" => {
            require_confirm(options, "memory revise")?;
            let memory_id =
                options
                    .memory_id
                    .clone()
                    .unwrap_or(positional(options, 0, "memory_id")?);
            let reason = options.reason.clone().unwrap_or_else(|| "revised".into());
            json!(service.revise_memory(
                &resident,
                &actor,
                &memory_id,
                expected,
                draft(options)?,
                rc_runtime::memory::MemoryChangeKind::Revised,
                &reason,
                timestamp
            )?)
        }
        "correct" => {
            require_confirm(options, "memory correct")?;
            let memory_id =
                options
                    .memory_id
                    .clone()
                    .unwrap_or(positional(options, 0, "memory_id")?);
            let reason = options.reason.clone().unwrap_or_else(|| "corrected".into());
            json!(service.correct_memory(
                &resident,
                &actor,
                &memory_id,
                expected,
                draft(options)?,
                &reason,
                timestamp
            )?)
        }
        "retire" => {
            require_confirm(options, "memory retire")?;
            let memory_id =
                options
                    .memory_id
                    .clone()
                    .unwrap_or(positional(options, 0, "memory_id")?);
            let reason = options.reason.clone().unwrap_or_else(|| "retired".into());
            json!(
                service
                    .retire_memory(&resident, &actor, &memory_id, expected, &reason, timestamp)?
            )
        }
        "link" => {
            require_confirm(options, "memory link")?;
            let from = options
                .positional
                .first()
                .cloned()
                .unwrap_or_else(|| options.memory_id.clone().unwrap_or_default());
            let to = options.positional.get(1).cloned().unwrap_or_default();
            if from.is_empty() || to.is_empty() {
                return Err(CliError::usage(
                    "memory link requires <from_memory_id> <to_memory_id>",
                ));
            }
            let relation = match options.relation.as_deref() {
                Some(code) => MemoryLinkRelation::parse(code)
                    .ok_or_else(|| CliError::usage(format!("unknown relation `{code}`")))?,
                None => MemoryLinkRelation::Related,
            };
            json!(service.link_memories(
                &resident,
                &actor,
                &from,
                &to,
                relation,
                options.note.clone(),
                timestamp
            )?)
        }
        "backend-put" => {
            require_confirm(options, "memory backend-put")?;
            let memory_id =
                options
                    .memory_id
                    .clone()
                    .unwrap_or(positional(options, 0, "memory_id")?);
            json!(service.put_to_backend(
                &resident,
                &actor,
                &memory_id,
                expected,
                options.note.clone(),
                timestamp
            )?)
        }
        "backend-list" => json!(service.browse_backend(&resident)?),
        "backend-restore" => {
            require_confirm(options, "memory backend-restore")?;
            let memory_id =
                options
                    .memory_id
                    .clone()
                    .unwrap_or(positional(options, 0, "memory_id")?);
            json!(service.restore_from_backend(&resident, &actor, &memory_id, expected, timestamp)?)
        }
        "forget" => {
            require_confirm(options, "memory forget")?;
            let memory_id =
                options
                    .memory_id
                    .clone()
                    .unwrap_or(positional(options, 0, "memory_id")?);
            json!(service.forget_memory(
                &resident,
                &actor,
                &memory_id,
                expected,
                options.reason.clone(),
                timestamp
            )?)
        }
        "offer" => {
            require_confirm(options, "memory offer")?;
            let proposer = actor.clone();
            json!(service.create_offer(&resident, &proposer, offer_request(options)?, timestamp)?)
        }
        "offers" | "offer-list" => {
            let status = match options.status.as_deref() {
                Some(code) => Some(
                    MemoryOfferStatus::parse(code)
                        .ok_or_else(|| CliError::usage(format!("unknown offer status `{code}`")))?,
                ),
                None => None,
            };
            json!(service.list_offers(&resident, status)?)
        }
        "offer-edit" => {
            require_confirm(options, "memory offer-edit")?;
            let offer_id = options
                .offer_id
                .clone()
                .unwrap_or(positional(options, 0, "offer_id")?);
            json!(service.edit_offer(
                &resident,
                &offer_id,
                expected,
                offer_request(options)?,
                timestamp
            )?)
        }
        "offer-accept" => {
            require_confirm(options, "memory offer-accept")?;
            let offer_id = options
                .offer_id
                .clone()
                .unwrap_or(positional(options, 0, "offer_id")?);
            json!(service.accept_offer(&resident, &actor, &offer_id, expected, timestamp)?)
        }
        "offer-decline" => {
            require_confirm(options, "memory offer-decline")?;
            let offer_id = options
                .offer_id
                .clone()
                .unwrap_or(positional(options, 0, "offer_id")?);
            json!(service.decline_offer(
                &resident,
                &offer_id,
                expected,
                options.note.clone(),
                timestamp
            )?)
        }
        "offer-defer" => {
            require_confirm(options, "memory offer-defer")?;
            let offer_id = options
                .offer_id
                .clone()
                .unwrap_or(positional(options, 0, "offer_id")?);
            json!(service.defer_offer(
                &resident,
                &offer_id,
                expected,
                options.note.clone(),
                timestamp
            )?)
        }
        "album-list" => json!(service.list_albums(&resident)?),
        "album-create" => {
            require_confirm(options, "memory album-create")?;
            let order = match options.order.as_deref() {
                Some(code) => Some(
                    MemoryAlbumOrder::parse(code)
                        .ok_or_else(|| CliError::usage(format!("unknown album order `{code}`")))?,
                ),
                None => None,
            };
            json!(
                service.create_album(
                    &resident,
                    &actor,
                    CreateAlbumRequest {
                        title: options
                            .title
                            .clone()
                            .ok_or_else(|| CliError::usage("--title is required"))?,
                        description: options.description.clone().or_else(|| options.note.clone()),
                        tags: options.tags.clone(),
                        order,
                    },
                    timestamp
                )?
            )
        }
        "album-show" => {
            let album_id = options
                .album_id
                .clone()
                .unwrap_or(positional(options, 0, "album_id")?);
            json!(service.browse_album(&resident, &album_id)?)
        }
        "album-update" => {
            require_confirm(options, "memory album-update")?;
            let album_id = options
                .album_id
                .clone()
                .unwrap_or(positional(options, 0, "album_id")?);
            let order = match options.order.as_deref() {
                Some(code) => Some(
                    MemoryAlbumOrder::parse(code)
                        .ok_or_else(|| CliError::usage(format!("unknown album order `{code}`")))?,
                ),
                None => None,
            };
            json!(service.update_album(
                &resident,
                &album_id,
                expected,
                UpdateAlbumRequest {
                    title: options.title.clone(),
                    description: options.description.clone().or_else(|| options.note.clone()),
                    tags: if options.tags.is_empty() {
                        None
                    } else {
                        Some(options.tags.clone())
                    },
                    order,
                },
                timestamp
            )?)
        }
        "album-add" => {
            require_confirm(options, "memory album-add")?;
            let album_id = options
                .album_id
                .clone()
                .unwrap_or(positional(options, 0, "album_id")?);
            let raw = options.item_json.clone().ok_or_else(|| {
                CliError::usage("--item-json is required (memory or artifact item)")
            })?;
            let item: AlbumItemKind =
                serde_json::from_str(&raw).map_err(|_| CliError::usage("invalid --item-json"))?;
            json!(service.add_album_item(
                &resident,
                &album_id,
                expected,
                AddAlbumItemRequest {
                    item,
                    annotation: options.annotation.clone(),
                    position: options.position,
                },
                timestamp
            )?)
        }
        "album-remove" => {
            require_confirm(options, "memory album-remove")?;
            let album_id = options
                .album_id
                .clone()
                .unwrap_or(positional(options, 0, "album_id")?);
            let item_id = positional(options, 1, "item_id")?;
            json!(service.remove_album_item(&resident, &album_id, expected, &item_id, timestamp)?)
        }
        "album-reorder" => {
            require_confirm(options, "memory album-reorder")?;
            let album_id = options
                .album_id
                .clone()
                .unwrap_or(positional(options, 0, "album_id")?);
            json!(service.reorder_album(
                &resident,
                &album_id,
                expected,
                options.item_ids.clone(),
                timestamp
            )?)
        }
        "share-create" => {
            require_confirm(options, "memory share-create")?;
            let scope = MemoryShareScope::parse(
                &options
                    .scope
                    .clone()
                    .ok_or_else(|| CliError::usage("--scope memory|fragment|album is required"))?,
            )
            .ok_or_else(|| CliError::usage("--scope must be memory, fragment or album"))?;
            json!(
                service.create_share(
                    &resident,
                    CreateShareRequest {
                        recipient_resident_id: options
                            .recipient
                            .clone()
                            .ok_or_else(|| CliError::usage("--recipient <res_id> is required"))?,
                        scope,
                        scope_id: options
                            .scope_id
                            .clone()
                            .ok_or_else(|| CliError::usage("--scope-id is required"))?,
                        version: options.version,
                        fragment_text: options.fragment.clone(),
                        note: options.note.clone(),
                        expires_at: options.expires_at,
                    },
                    timestamp
                )?
            )
        }
        "share-list" | "shares" => json!(service.list_shares(&resident)?),
        "share-received" => json!(service.list_received_shares(&resident, timestamp)?),
        "share-read" => {
            let share_id = options
                .share_id
                .clone()
                .unwrap_or(positional(options, 0, "share_id")?);
            json!(service.read_share(&resident, &share_id, timestamp)?)
        }
        "share-revoke" => {
            require_confirm(options, "memory share-revoke")?;
            let share_id = options
                .share_id
                .clone()
                .unwrap_or(positional(options, 0, "share_id")?);
            json!(service.revoke_share(&resident, &share_id, expected, timestamp)?)
        }
        "export" => {
            let format = match options.format.as_deref() {
                Some(code) => MemoryExportFormat::parse(code)
                    .ok_or_else(|| CliError::usage(format!("unknown format `{code}`")))?,
                None => MemoryExportFormat::Json,
            };
            json!(service.export_personal_memory(
                &resident,
                format,
                options.include_history,
                timestamp
            )?)
        }
        "time" => {
            if let Some(memory_id) = options
                .memory_id
                .clone()
                .or_else(|| options.positional.first().cloned())
            {
                json!(service.memory_time_facts(&resident, &memory_id, timestamp)?)
            } else {
                json!(service.resident_time_facts(&resident, timestamp)?)
            }
        }
        other => return Err(CliError::usage(format!("unknown memory command `{other}`"))),
    };
    Ok(json!({"ok": true, "data": result}))
}
