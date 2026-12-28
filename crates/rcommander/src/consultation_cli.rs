//! Headless owner CLI for durable consultations and work requests (Milestone 2E.6).
//!
//! Opens the profile-bound session database directly; never boots the GUI, never starts
//! inference, never runs an external agent. Read-only commands are passive; every owner state
//! change requires `--confirm`.

use rc_core::audit::AuditLog;
use rc_core::config::config_dir;
use rc_runtime::agent_consultation::{
    AgentConsultationService, CreateConversationRequest, MAX_CONVERSATION_PAYLOAD_BYTES,
};
use rc_runtime::agent_provider_tools::SharedAuditSink;
use rc_runtime::durable_tasks::SqliteTaskStore;
use rc_runtime::external_sessions::ExternalSessionService;
use rc_runtime::session_store::{SESSION_DATABASE_FILE, profile_identity};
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
    kind: Option<String>,
    session_id: Option<String>,
    title: Option<String>,
    body: Option<String>,
    deliverable: Option<String>,
    scope: Option<String>,
    idempotency_key: Option<String>,
    task_id: Option<String>,
    message_id: Option<String>,
    text: Option<String>,
    reason: Option<String>,
    expires_seconds: Option<i64>,
    limit: Option<usize>,
    positional: Vec<String>,
}

fn parse(args: &[String]) -> Result<Options, CliError> {
    let mut options = Options::default();
    let mut index = 0;
    while index < args.len() {
        let argument = &args[index];
        let mut take_value = |label: &str| -> Result<String, CliError> {
            index += 1;
            args.get(index)
                .cloned()
                .ok_or_else(|| CliError::usage(format!("missing value for {label}")))
        };
        match argument.as_str() {
            "--json" => options.json = true,
            "--confirm" => options.confirm = true,
            "--kind" => options.kind = Some(take_value("--kind")?),
            "--session-id" => options.session_id = Some(take_value("--session-id")?),
            "--title" => options.title = Some(take_value("--title")?),
            "--body" => options.body = Some(take_value("--body")?),
            "--deliverable" => options.deliverable = Some(take_value("--deliverable")?),
            "--scope" => options.scope = Some(take_value("--scope")?),
            "--idempotency-key" => options.idempotency_key = Some(take_value("--idempotency-key")?),
            "--task" => options.task_id = Some(take_value("--task")?),
            "--message-id" => options.message_id = Some(take_value("--message-id")?),
            "--text" => options.text = Some(take_value("--text")?),
            "--reason" => options.reason = Some(take_value("--reason")?),
            "--expires-seconds" => {
                let value = take_value("--expires-seconds")?;
                options.expires_seconds = Some(
                    value
                        .parse::<i64>()
                        .map_err(|_| CliError::usage("--expires-seconds expects an integer"))?,
                );
            }
            "--limit" => {
                let value = take_value("--limit")?;
                options.limit = Some(
                    value
                        .parse::<usize>()
                        .map_err(|_| CliError::usage("--limit expects a positive integer"))?,
                );
            }
            flag if flag.starts_with('-') => {
                return Err(CliError::usage(format!("unknown option {flag}")));
            }
            value => options.positional.push(value.to_string()),
        }
        index += 1;
    }
    Ok(options)
}

fn now_unix() -> i64 {
    chrono::Local::now().timestamp()
}

fn open_service() -> Result<AgentConsultationService, CliError> {
    let dir = config_dir();
    std::fs::create_dir_all(&dir).map_err(|error| {
        CliError::failed(
            "profile_unavailable",
            format!("profile directory unavailable: {error}"),
        )
    })?;
    let profile_id = profile_identity(&dir);
    let store = SqliteTaskStore::open_for_profile(dir.join(SESSION_DATABASE_FILE), &profile_id)
        .map_err(|error| {
            CliError::failed(
                error.code(),
                format!("session database unavailable: {error}"),
            )
        })?;
    let audit = SharedAuditSink::new(AuditLog::new(dir.join("audit.log"), true));
    let external =
        ExternalSessionService::new(store.clone(), dir.join("task-evidence"), profile_id)
            .with_observer(true)
            .with_audit(Some(audit));
    Ok(AgentConsultationService::new(store, external))
}

pub fn run(args: &[String]) -> Option<i32> {
    let first = args.first()?.as_str();
    if first != "consultations" {
        return None;
    }
    let options = match parse(&args[1..]) {
        Ok(options) => options,
        Err(error) => return Some(report_error("consultations", &error, false)),
    };
    let subcommand = options.positional.first().cloned().unwrap_or_default();
    let command = format!("consultations.{subcommand}");
    match dispatch(&subcommand, &options) {
        Ok((passive, data, human)) => {
            if options.json {
                print_json(&json!({
                    "schema_version": 1,
                    "command": command,
                    "ok": true,
                    "passive": passive,
                    "data": data,
                }));
            } else {
                for line in human {
                    println!("{line}");
                }
            }
            Some(EXIT_OK)
        }
        Err(error) => Some(report_error(&command, &error, options.json)),
    }
}

fn dispatch(subcommand: &str, options: &Options) -> Result<(bool, Value, Vec<String>), CliError> {
    match subcommand {
        "list" => {
            let service = open_service()?;
            let now = now_unix();
            let views = service
                .list_owner_views(now)
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = views
                .iter()
                .map(|view| {
                    format!(
                        "{}  {}  {}  {}  needs_owner={}  {}",
                        view.id,
                        view.kind.code(),
                        view.state.code(),
                        view.responder_agent_id,
                        view.needs_owner,
                        view.title
                    )
                })
                .collect();
            Ok((true, json!({"conversations": views}), lines))
        }
        "inspect" => {
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage("usage: rcommander consultations inspect <id> [--json]")
            })?;
            let service = open_service()?;
            let detail = service
                .owner_detail(id, now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?
                .ok_or_else(|| {
                    CliError::failed("conversation_not_found", "Conversation not found.")
                })?;
            let lines = vec![
                format!(
                    "{}  {}  {}",
                    detail.conversation.id,
                    detail.conversation.kind.code(),
                    detail.conversation.state.code()
                ),
                format!(
                    "responder: {} ({})",
                    detail.conversation.responder_agent_id,
                    detail
                        .conversation
                        .responder_session_state
                        .as_deref()
                        .unwrap_or("unknown")
                ),
                format!(
                    "request task: {}  reply task: {}  turns: {}/{}",
                    detail.request_task_state,
                    detail.reply_task_state,
                    detail.conversation.turns_used,
                    detail.conversation.max_turns
                ),
                format!(
                    "needs owner: {}  {:?}",
                    detail.conversation.needs_owner, detail.needs_owner_reasons
                ),
                format!("messages: {}", detail.messages.len()),
            ];
            Ok((
                true,
                serde_json::to_value(&detail).unwrap_or(json!({})),
                lines,
            ))
        }
        "create" => {
            require_confirm(options)?;
            let kind = options
                .kind
                .as_deref()
                .ok_or_else(|| CliError::usage("--kind consultation|work_request is required"))?;
            let body = options
                .body
                .clone()
                .ok_or_else(|| CliError::usage("--body is required"))?;
            if body.len() > MAX_CONVERSATION_PAYLOAD_BYTES {
                return Err(CliError::usage(format!(
                    "--body exceeds {MAX_CONVERSATION_PAYLOAD_BYTES} bytes"
                )));
            }
            let request = CreateConversationRequest {
                requester_agent_id: "rc.orchestrator".into(),
                responder_session_id: options
                    .session_id
                    .clone()
                    .ok_or_else(|| CliError::usage("--session-id is required"))?,
                title: options
                    .title
                    .clone()
                    .ok_or_else(|| CliError::usage("--title is required"))?,
                body,
                scope: options.scope.clone(),
                deliverable: options.deliverable.clone(),
                acceptance_criteria: None,
                originating_task_id: options.task_id.clone(),
                parent_request_id: None,
                idempotency_key: options
                    .idempotency_key
                    .clone()
                    .ok_or_else(|| CliError::usage("--idempotency-key is required"))?,
                correlation_id: None,
                expires_in_seconds: options.expires_seconds,
                priority: None,
                language: Some("en".into()),
                artifact_refs: Vec::new(),
                evidence_refs: Vec::new(),
            };
            let service = open_service()?;
            let now = now_unix();
            let created = match kind {
                "consultation" => service.create_consultation(request, now),
                "work_request" | "work-request" => service.create_work_request(request, now),
                other => {
                    return Err(CliError::usage(format!(
                        "unknown --kind `{other}`; expected consultation or work_request"
                    )));
                }
            }
            .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![
                format!(
                    "conversation: {}",
                    created["conversation_id"].as_str().unwrap_or("")
                ),
                format!("state: {}", created["state"].as_str().unwrap_or("")),
                format!(
                    "request_message: {}",
                    created["request_message_id"].as_str().unwrap_or("")
                ),
            ];
            Ok((false, created, lines))
        }
        "answer-clarification" => {
            require_confirm(options)?;
            let id = options
                .positional
                .get(1)
                .ok_or_else(|| CliError::usage("usage: rcommander consultations answer-clarification <id> --message-id M --text T --idempotency-key K --confirm"))?;
            let service = open_service()?;
            let result = service
                .answer_clarification(
                    "rc.orchestrator",
                    id,
                    options
                        .message_id
                        .as_deref()
                        .ok_or_else(|| CliError::usage("--message-id is required"))?,
                    options
                        .idempotency_key
                        .as_deref()
                        .ok_or_else(|| CliError::usage("--idempotency-key is required"))?,
                    options
                        .text
                        .as_deref()
                        .ok_or_else(|| CliError::usage("--text is required"))?,
                    now_unix(),
                )
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![
                format!(
                    "conversation: {}",
                    result["conversation_id"].as_str().unwrap_or("")
                ),
                format!("message: {}", result["message_id"].as_str().unwrap_or("")),
            ];
            Ok((false, result, lines))
        }
        "accept-result" => {
            require_confirm(options)?;
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultations accept-result <id> [--reason TEXT] --confirm",
                )
            })?;
            let service = open_service()?;
            let result = service
                .accept_work_result(
                    id,
                    "owner",
                    options.reason.as_deref().or(Some("owner accepted in CLI")),
                    now_unix(),
                )
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![format!(
                "conversation: {}  state: {}",
                result["conversation_id"].as_str().unwrap_or(""),
                result["state"].as_str().unwrap_or("")
            )];
            Ok((false, result, lines))
        }
        "cancel" => {
            require_confirm(options)?;
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultations cancel <id> [--reason TEXT] --confirm",
                )
            })?;
            let service = open_service()?;
            let result = service
                .cancel_conversation(id, "owner", options.reason.as_deref(), now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![format!(
                "conversation: {}  state: {}  external_agent_process_terminated=false",
                result["conversation_id"].as_str().unwrap_or(""),
                result["state"].as_str().unwrap_or("")
            )];
            Ok((false, result, lines))
        }
        "expire" => {
            require_confirm(options)?;
            let service = open_service()?;
            let expired = service
                .expire_due(now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            Ok((
                false,
                json!({"expired": expired}),
                vec![format!("expired: {expired}")],
            ))
        }
        "" | "help" => Err(CliError::usage(
            "usage: rcommander consultations list [--limit N] [--json]\n\
             \x20      rcommander consultations inspect <id> [--json]\n\
             \x20      rcommander consultations create --kind consultation|work_request --session-id ID --title T --body TEXT --idempotency-key K [--deliverable D] [--scope S] [--task TASK_ID] [--expires-seconds N] --confirm [--json]\n\
             \x20      rcommander consultations answer-clarification <id> --message-id M --text T --idempotency-key K --confirm [--json]\n\
             \x20      rcommander consultations accept-result <id> [--reason TEXT] --confirm [--json]\n\
             \x20      rcommander consultations cancel <id> [--reason TEXT] --confirm [--json]\n\
             \x20      rcommander consultations expire --limit N --confirm [--json]",
        )),
        other => Err(CliError::usage(format!(
            "unknown consultations subcommand `{other}`"
        ))),
    }
}

fn require_confirm(options: &Options) -> Result<(), CliError> {
    if options.confirm {
        Ok(())
    } else {
        Err(CliError::usage(
            "this command changes durable owner state; pass --confirm to proceed",
        ))
    }
}

fn report_error(command: &str, error: &CliError, json_output: bool) -> i32 {
    if json_output {
        print_json(&json!({
            "schema_version": 1,
            "command": command,
            "ok": false,
            "error": {"code": error.code, "message": error.message},
        }));
    } else {
        eprintln!("rcommander {command}: {}: {}", error.code, error.message);
    }
    error.exit
}

fn print_json(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".into())
    );
}
