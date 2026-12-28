//! Headless owner CLI for external agent sessions (Milestone 2E.5).
//!
//! Open the profile-bound session database directly; never boot the GUI, never start inference
//! and never contact a provider. Read-only commands are passive; every state change requires
//! `--confirm`. The owner is the only actor that can approve, reject, revoke or close a session.

use rc_core::agent_tools::AgentToolPermission;
use rc_core::audit::AuditLog;
use rc_core::config::config_dir;
use rc_runtime::agent_provider_tools::SharedAuditSink;
use rc_runtime::durable_tasks::SqliteTaskStore;
use rc_runtime::external_sessions::{
    ExternalSessionApproval, ExternalSessionError, ExternalSessionService, ExternalTaskType,
};
use rc_runtime::session_store::{SESSION_DATABASE_FILE, profile_identity};
use serde_json::{Value, json};

const EXIT_OK: i32 = 0;
const EXIT_FAILED: i32 = 1;
const EXIT_USAGE: i32 = 2;
const SCHEMA_VERSION: u32 = 1;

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
    fn external(error: ExternalSessionError) -> Self {
        Self::failed(error.code(), error.message())
    }
}

#[derive(Default)]
struct Options {
    json: bool,
    confirm: bool,
    any_task: bool,
    permissions: Option<String>,
    task_types: Option<String>,
    tasks: Option<String>,
    expires_seconds: Option<i64>,
    max_submissions: Option<u32>,
    reason: Option<String>,
    project: Option<String>,
    workspace: Option<String>,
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
            "--any-task" => options.any_task = true,
            "--permissions" => options.permissions = Some(take_value("--permissions")?),
            "--task-types" => options.task_types = Some(take_value("--task-types")?),
            "--tasks" => options.tasks = Some(take_value("--tasks")?),
            "--expires-seconds" => {
                let value = take_value("--expires-seconds")?;
                options.expires_seconds = Some(
                    value
                        .parse::<i64>()
                        .map_err(|_| CliError::usage("--expires-seconds expects an integer"))?,
                );
            }
            "--max-submissions" => {
                let value = take_value("--max-submissions")?;
                options.max_submissions = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| CliError::usage("--max-submissions expects an integer"))?,
                );
            }
            "--reason" => options.reason = Some(take_value("--reason")?),
            "--project" => options.project = Some(take_value("--project")?),
            "--workspace" => options.workspace = Some(take_value("--workspace")?),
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

fn open_service() -> Result<ExternalSessionService, CliError> {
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
    Ok(
        ExternalSessionService::new(store, dir.join("task-evidence"), profile_id)
            .with_observer(true)
            .with_audit(Some(audit)),
    )
}

pub fn run(args: &[String]) -> Option<i32> {
    let first = args.first()?.as_str();
    if first != "external-sessions" {
        return None;
    }
    let options = match parse(&args[1..]) {
        Ok(options) => options,
        Err(error) => return Some(report_error("external-sessions", &error, false)),
    };
    let subcommand = options.positional.first().cloned().unwrap_or_default();
    let command = format!("external-sessions.{subcommand}");
    match dispatch(&subcommand, &options) {
        Ok((passive, data, human)) => {
            if options.json {
                print_json(&json!({
                    "schema_version": SCHEMA_VERSION,
                    "command": command,
                    "ok": true,
                    "passive": passive,
                    "data": data,
                }));
            } else {
                print_lines(&human);
            }
            Some(EXIT_OK)
        }
        Err(error) => Some(report_error(&command, &error, options.json)),
    }
}

fn dispatch(subcommand: &str, options: &Options) -> Result<(bool, Value, Vec<String>), CliError> {
    match subcommand {
        "list" => list(options),
        "inspect" => inspect(options),
        "approve" => approve(options),
        "reject" => reject(options),
        "revoke" => revoke(options),
        "close" => close(options),
        "run-pending" => run_pending(options),
        _ => Err(CliError::usage(
            "usage: rcommander external-sessions list|inspect <id> [--json]\n\
             \x20      rcommander external-sessions approve <id> [--permissions a,b] [--task-types a,b]\n\
             \x20          [--tasks id,id] [--any-task] [--expires-seconds N] [--max-submissions N]\n\
             \x20          [--project P] [--workspace W] --confirm [--json]\n\
             \x20      rcommander external-sessions reject|revoke|close <id> [--reason TEXT] --confirm [--json]\n\
             \x20      rcommander external-sessions run-pending [--limit N] --confirm [--json]",
        )),
    }
}

fn require_confirm(options: &Options, what: &str) -> Result<(), CliError> {
    if options.confirm {
        Ok(())
    } else {
        Err(CliError::failed(
            "confirmation_required",
            format!("{what} changes durable state; repeat with --confirm"),
        ))
    }
}

fn require_id(options: &Options) -> Result<String, CliError> {
    options
        .positional
        .get(1)
        .cloned()
        .ok_or_else(|| CliError::usage("a session id is required"))
}

fn list(options: &Options) -> Result<(bool, Value, Vec<String>), CliError> {
    let _ = options;
    let service = open_service()?;
    let views = service
        .list_owner_views(now_unix())
        .map_err(CliError::external)?;
    let human: Vec<String> = if views.is_empty() {
        vec!["No external agent sessions.".into()]
    } else {
        views
            .iter()
            .map(|view| {
                format!(
                    "{}  {}  client={}  agent={}  state={}  permissions={}  expires_at={}",
                    view.id,
                    view.client_display_name,
                    view.client_id,
                    view.logical_agent_id,
                    view.state_code,
                    if view.granted_permissions.is_empty() {
                        "-".to_string()
                    } else {
                        view.granted_permissions.join(",")
                    },
                    view.expires_at
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "-".into())
                )
            })
            .collect()
    };
    Ok((true, json!({ "sessions": views }), human))
}

fn inspect(options: &Options) -> Result<(bool, Value, Vec<String>), CliError> {
    let id = require_id(options)?;
    let service = open_service()?;
    let detail = service
        .owner_detail(&id, now_unix())
        .map_err(CliError::external)?
        .ok_or_else(|| CliError::failed("session_not_found", "No session matches that id."))?;
    let human = vec![
        format!("session: {}", detail.session.id),
        format!(
            "client: {} ({}) instance={} transport={} origin={} verified_by={}",
            detail.session.client_display_name,
            detail.session.client_id,
            detail.client_instance_id,
            detail.transport,
            detail.origin_kind,
            detail.origin_verified_by
        ),
        format!("logical agent: {}", detail.session.logical_agent_id),
        format!("state: {}", detail.session.state_code),
        format!(
            "requested permissions: {}",
            detail.session.requested_permissions.join(",")
        ),
        format!(
            "granted permissions: {}",
            if detail.session.granted_permissions.is_empty() {
                "-".to_string()
            } else {
                detail.session.granted_permissions.join(",")
            }
        ),
        format!("expires_at: {:?}", detail.session.expires_at),
        format!("tasks: {}", detail.tasks.len()),
        format!("waiting: {}", detail.watching.len()),
        format!("pending results: {}", detail.pending_results.len()),
    ];
    Ok((true, json!(detail), human))
}

fn approve(options: &Options) -> Result<(bool, Value, Vec<String>), CliError> {
    require_confirm(options, "approving a session")?;
    let id = require_id(options)?;
    let service = open_service()?;
    let permissions = match &options.permissions {
        None => None,
        Some(text) => {
            let mut values = Vec::new();
            for code in text
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
            {
                let permission = AgentToolPermission::parse_code(code)
                    .ok_or_else(|| CliError::usage(format!("unknown permission code `{code}`")))?;
                values.push(permission);
            }
            Some(values)
        }
    };
    let task_types = match &options.task_types {
        None => None,
        Some(text) => {
            let mut values = Vec::new();
            for code in text
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
            {
                let task_type = ExternalTaskType::parse(code)
                    .ok_or_else(|| CliError::usage(format!("unknown task type `{code}`")))?;
                values.push(task_type);
            }
            Some(values)
        }
    };
    let task_ids = options.tasks.as_ref().map(|text| {
        text.split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>()
    });
    let approval = ExternalSessionApproval {
        permissions,
        task_types,
        task_ids,
        allow_any_task: options.any_task,
        duration_seconds: options.expires_seconds,
        project_ref: options.project.clone(),
        workspace_ref: options.workspace.clone(),
        max_submissions: options.max_submissions,
    };
    let response = service
        .approve_session(&id, "owner", Some(approval), now_unix())
        .map_err(CliError::external)?;
    Ok((
        false,
        response,
        vec![format!(
            "Approved external session {id} with the exact requested scope."
        )],
    ))
}

fn reject(options: &Options) -> Result<(bool, Value, Vec<String>), CliError> {
    require_confirm(options, "rejecting a session")?;
    let id = require_id(options)?;
    let service = open_service()?;
    let response = service
        .reject_session(&id, "owner", options.reason.as_deref(), now_unix())
        .map_err(CliError::external)?;
    Ok((
        false,
        response,
        vec![format!("Rejected external session {id}.")],
    ))
}

fn revoke(options: &Options) -> Result<(bool, Value, Vec<String>), CliError> {
    require_confirm(options, "revoking a session")?;
    let id = require_id(options)?;
    let service = open_service()?;
    let response = service
        .revoke_session(&id, "owner", options.reason.as_deref(), now_unix())
        .map_err(CliError::external)?;
    Ok((
        false,
        response,
        vec![format!(
            "Revoked external session {id}; further access is denied."
        )],
    ))
}

fn close(options: &Options) -> Result<(bool, Value, Vec<String>), CliError> {
    require_confirm(options, "closing a session")?;
    let id = require_id(options)?;
    let service = open_service()?;
    let response = service
        .close_session_by_owner(&id, "owner", options.reason.as_deref(), now_unix())
        .map_err(CliError::external)?;
    Ok((
        false,
        response,
        vec![format!(
            "Closed external session {id}; tasks were not modified."
        )],
    ))
}

fn run_pending(options: &Options) -> Result<(bool, Value, Vec<String>), CliError> {
    require_confirm(options, "executing queued deterministic tasks")?;
    let service = open_service()?;
    let now = now_unix();
    let tick = service.tick_waits(now).map_err(CliError::external)?;
    let report = service
        .execute_queued_tasks(options.limit.unwrap_or(10), now)
        .map_err(CliError::external)?;
    let human = vec![format!(
        "Queued tasks: examined={} completed={} failed={} skipped={} uncertain={}",
        report.examined, report.completed, report.failed, report.skipped, report.marked_uncertain
    )];
    Ok((false, json!({ "report": report, "wait_tick": tick }), human))
}

fn print_json(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_string())
    );
}

fn print_lines(lines: &[String]) {
    for line in lines {
        println!("{line}");
    }
}

fn report_error(command: &str, error: &CliError, json: bool) -> i32 {
    if json {
        print_json(&json!({
            "schema_version": SCHEMA_VERSION,
            "command": command,
            "ok": false,
            "error": {"code": error.code, "message": error.message},
        }));
    } else {
        eprintln!("rcommander: {}: {}", error.code, error.message);
    }
    error.exit
}
