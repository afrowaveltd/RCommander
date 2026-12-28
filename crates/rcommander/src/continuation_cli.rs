//! Headless CLI for durable tasks, waits, continuation events and continuation sections
//! (Milestone 2E.4).
//!
//! These commands open the profile's durable task store directly: they never boot the GUI, never
//! run startup reconciliation, never start inference and never contact a provider. Read-only
//! inspection is clearly separated from state-changing commands, which require `--confirm`.
//! A wait registered here persists durably, but no observer is active after this process exits
//! (`observer_after_exit: "none"`); observation resumes only in a process that actually runs the
//! waiting service.

use rc_core::config::config_dir;
use rc_runtime::durable_tasks::{
    ActivityFilter, SqliteTaskStore, TaskError, TaskQuery, TaskState, TaskStore,
};
use rc_runtime::session_store::{SESSION_DATABASE_FILE, StorageError};
use rc_runtime::task_continuation_flow::{
    ContinuationBlockCode, MAX_DECISIONS_PAGE, retrieve_continuation_section, review_continuation,
};
use rc_runtime::task_events::{
    ContinuationDeliveryState, ContinuationEventQuery, ContinuationEventRecord,
};
use rc_runtime::task_wait_service::{TaskWaitService, WaitRegistration};
use rc_runtime::workplace_tasks::WorkplaceOperationalService;
use serde_json::{Value, json};

const EXIT_OK: i32 = 0;
const EXIT_FAILED: i32 = 1;
const EXIT_USAGE: i32 = 2;
const SCHEMA_VERSION: u32 = 1;
const DEFAULT_LIMIT: usize = 20;
const MAX_LIMIT: usize = 100;

trait CliStoreError {
    fn code(&self) -> &'static str;
    fn message(&self) -> String;
}

impl CliStoreError for TaskError {
    fn code(&self) -> &'static str {
        TaskError::code(self)
    }
    fn message(&self) -> String {
        self.to_string()
    }
}

impl CliStoreError for StorageError {
    fn code(&self) -> &'static str {
        StorageError::code(self)
    }
    fn message(&self) -> String {
        self.to_string()
    }
}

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
    fn task(error: impl CliStoreError) -> Self {
        Self::failed(error.code(), error.message())
    }
}

#[derive(Default)]
struct Options {
    json: bool,
    confirm: bool,
    include_fenced: bool,
    limit: Option<usize>,
    offset: usize,
    task: Option<String>,
    recipient: Option<String>,
    state: Option<String>,
    kind: Option<String>,
    awaited: Option<String>,
    path: Option<String>,
    pid: Option<u32>,
    at: Option<i64>,
    after_seconds: Option<i64>,
    decision_id: Option<String>,
    dependency: Option<String>,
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
            "--include-fenced" => options.include_fenced = true,
            "--limit" => {
                let value = take_value("--limit")?;
                options.limit = Some(
                    value
                        .parse::<usize>()
                        .map_err(|_| CliError::usage("--limit expects a positive integer"))?,
                );
            }
            "--offset" => {
                let value = take_value("--offset")?;
                options.offset = value
                    .parse::<usize>()
                    .map_err(|_| CliError::usage("--offset expects a non-negative integer"))?;
            }
            "--task" => options.task = Some(take_value("--task")?),
            "--recipient" => options.recipient = Some(take_value("--recipient")?),
            "--state" => options.state = Some(take_value("--state")?),
            "--kind" => options.kind = Some(take_value("--kind")?),
            "--awaited" => options.awaited = Some(take_value("--awaited")?),
            "--path" => options.path = Some(take_value("--path")?),
            "--pid" => {
                let value = take_value("--pid")?;
                options.pid = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| CliError::usage("--pid expects a process id"))?,
                );
            }
            "--at" => {
                let value = take_value("--at")?;
                options.at = Some(
                    value
                        .parse::<i64>()
                        .map_err(|_| CliError::usage("--at expects a Unix timestamp"))?,
                );
            }
            "--after-seconds" => {
                let value = take_value("--after-seconds")?;
                options.after_seconds = Some(
                    value
                        .parse::<i64>()
                        .map_err(|_| CliError::usage("--after-seconds expects an integer"))?,
                );
            }
            "--decision-id" => options.decision_id = Some(take_value("--decision-id")?),
            "--dependency" => options.dependency = Some(take_value("--dependency")?),
            flag if flag.starts_with('-') => {
                return Err(CliError::usage(format!("unknown option {flag}")));
            }
            value => options.positional.push(value.to_string()),
        }
        index += 1;
    }
    Ok(options)
}

fn open_store() -> Result<SqliteTaskStore, CliError> {
    let path = config_dir().join(SESSION_DATABASE_FILE);
    SqliteTaskStore::open_or_create(path)
        .map_err(|error| CliError::failed(error.code(), format!("task store unavailable: {error}")))
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn limit(options: &Options) -> usize {
    options.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
}

fn envelope(command: &str, passive: bool, data: Value) -> Value {
    json!({
        "schema_version": SCHEMA_VERSION,
        "command": command,
        "ok": true,
        "passive": passive,
        "data": data,
    })
}

fn print_json(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".into())
    );
}

fn print_lines(lines: &[String]) {
    for line in lines {
        println!("{line}");
    }
}

pub fn run(args: &[String]) -> Option<i32> {
    let first = args.first()?.as_str();
    if !matches!(first, "tasks" | "waits" | "events") {
        return None;
    }
    let options = match parse(&args[1..]) {
        Ok(options) => options,
        Err(error) => return Some(report_error(&first_joined(first, args), &error, false)),
    };
    let command = format!(
        "{first}.{}",
        options.positional.first().map(String::as_str).unwrap_or("")
    );
    let outcome = dispatch(first, &options);
    match outcome {
        Ok((command, passive, data, human)) => {
            if options.json {
                print_json(&envelope(&command, passive, data));
            } else {
                print_lines(&human);
            }
            Some(EXIT_OK)
        }
        Err(error) => Some(report_error(&command, &error, options.json)),
    }
}

fn first_joined(first: &str, args: &[String]) -> String {
    format!("{first}.{}", args.get(1).map(String::as_str).unwrap_or(""))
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

fn require_confirm<'a>(options: &'a Options, what: &str) -> Result<(), CliError> {
    if options.confirm {
        Ok(())
    } else {
        Err(CliError::failed(
            "confirmation_required",
            format!("{what} changes durable state; repeat with --confirm"),
        ))
    }
}

fn dispatch(
    first: &str,
    options: &Options,
) -> Result<(String, bool, Value, Vec<String>), CliError> {
    match (first, options.positional.first().map(String::as_str)) {
        ("tasks", Some("list")) => tasks_list(options),
        ("tasks", Some("inspect")) => tasks_inspect(options),
        ("tasks", Some("continuation")) => tasks_continuation(options),
        ("tasks", Some("continuation-section")) => tasks_continuation_section(options),
        ("waits", Some("list")) => waits_list(options),
        ("waits", Some("inspect")) => waits_inspect(options),
        ("waits", Some("register")) => waits_register(options),
        ("waits", Some("stop-observation")) => waits_stop_observation(options),
        ("events", Some("list")) => events_list(options),
        ("events", Some("inspect")) => events_inspect(options),
        ("events", Some("acknowledge")) => events_acknowledge(options),
        ("events", Some("cancel")) => events_cancel(options),
        _ => Err(CliError::usage(
            "usage: rcommander tasks list|inspect <id>|continuation <id>|continuation-section <id> <section> [--json]\n\
             \x20      rcommander waits list|inspect <id>|register ...|stop-observation <id> [--json]\n\
             \x20      rcommander events list|inspect <id>|acknowledge <id> --confirm|cancel <id> --confirm [--json]",
        )),
    }
}

fn state_name(state: TaskState) -> &'static str {
    state.code()
}

fn tasks_list(options: &Options) -> Result<(String, bool, Value, Vec<String>), CliError> {
    let store = open_store()?;
    let state = match options.state.as_deref() {
        None => None,
        Some(value) => Some(
            TaskState::from_code(value)
                .ok_or_else(|| CliError::usage(format!("unknown task state '{value}'")))?,
        ),
    };
    let page = store
        .list_tasks(&TaskQuery {
            state,
            responsible_agent_id: options.recipient.clone(),
            parent_task_id: None,
            cursor: None,
            limit: limit(options),
        })
        .map_err(CliError::task)?;
    let tasks: Vec<Value> = page
        .tasks
        .iter()
        .map(|task| {
            json!({
                "id": task.id,
                "title": task.title,
                "state": state_name(task.state),
                "current_revision": task.current_revision,
                "responsible_agent_id": task.responsible_agent_id,
                "serving_model_id": task.serving_model_id,
                "current_attempt_id": task.current_attempt_id,
                "updated_at": task.updated_at,
            })
        })
        .collect();
    let human = page
        .tasks
        .iter()
        .map(|task| {
            format!(
                "{}  {}  rev={}  agent={}",
                task.id,
                task.state.code(),
                task.current_revision,
                task.responsible_agent_id.as_deref().unwrap_or("-")
            )
        })
        .collect();
    let data = json!({
        "tasks": tasks,
        "next_cursor": page.next_cursor,
        "has_more": page.has_more,
        "limit": limit(options),
    });
    Ok(("tasks.list".into(), true, data, human))
}

fn tasks_inspect(options: &Options) -> Result<(String, bool, Value, Vec<String>), CliError> {
    let task_id = options
        .positional
        .get(1)
        .ok_or_else(|| CliError::usage("tasks inspect requires a task id"))?;
    let store = open_store()?;
    let task = store
        .load_task(task_id)
        .map_err(CliError::task)?
        .ok_or_else(|| CliError::failed("not_found", format!("no task '{task_id}'")))?;
    let revisions = store.list_revisions(task_id).map_err(CliError::task)?;
    let attempts = store.list_attempts(task_id).map_err(CliError::task)?;
    let waits = store.list_waits(task_id).map_err(CliError::task)?;
    let events = store
        .list_continuation_events(&ContinuationEventQuery {
            recipient: None,
            task_id: Some(task_id.clone()),
            waiting_id: None,
            delivery_state: None,
            include_fenced: true,
            limit: limit(options),
        })
        .map_err(CliError::task)?;
    let continuation = store.continuation(task_id).map_err(CliError::task)?;
    let decisions = store
        .continuation_decisions_for_task(task_id, MAX_DECISIONS_PAGE)
        .unwrap_or_default();
    let activity = store
        .list_activity(&ActivityFilter {
            task_id: Some(task_id.clone()),
            agent_id: None,
            kind: None,
            before_id: None,
            limit: limit(options),
        })
        .map_err(CliError::task)?;
    let data = json!({
        "task": task,
        "revisions": revisions,
        "attempts": attempts,
        "waits": waits,
        "continuation_events": events,
        "continuation": continuation,
        "decisions": decisions,
        "activity": activity.events,
    });
    let human = vec![
        format!("task: {} ({})", task.id, task.state.code()),
        format!("title: {}", task.title),
        format!("objective: {}", task.objective),
        format!("revision: {}", task.current_revision),
        format!(
            "agent: {}",
            task.responsible_agent_id.as_deref().unwrap_or("-")
        ),
        format!("attempts: {}", attempts.len()),
        format!("waits: {}", waits.len()),
        format!("events: {}", events.len()),
        format!("decisions: {}", decisions.len()),
    ];
    Ok(("tasks.inspect".into(), true, data, human))
}

fn tasks_continuation(options: &Options) -> Result<(String, bool, Value, Vec<String>), CliError> {
    let task_id = options
        .positional
        .get(1)
        .ok_or_else(|| CliError::usage("tasks continuation requires a task id"))?;
    let store = open_store()?;
    let task = store
        .load_task(task_id)
        .map_err(CliError::task)?
        .ok_or_else(|| CliError::failed("not_found", format!("no task '{task_id}'")))?;
    let package = store
        .continuation(task_id)
        .map_err(CliError::task)?
        .ok_or_else(|| {
            CliError::failed(
                "not_found",
                format!("no continuation package for '{task_id}'"),
            )
        })?;
    let data = json!({
        "task_id": task.id,
        "continuation": package,
    });
    let human = vec![
        format!("task: {}", package.task_id),
        format!("revision: {}", package.latest_revision),
        format!("state: {}", package.state),
        format!("evidence_refs: {}", package.evidence_refs.len()),
        format!("omissions: {}", package.omissions.len()),
        format!(
            "safety_review_required: {}",
            package.requires_review_before_continue
        ),
    ];
    Ok(("tasks.continuation".into(), true, data, human))
}

fn tasks_continuation_section(
    options: &Options,
) -> Result<(String, bool, Value, Vec<String>), CliError> {
    let task_id = options
        .positional
        .get(1)
        .ok_or_else(|| CliError::usage("tasks continuation-section requires a task id"))?;
    let section = options
        .positional
        .get(2)
        .ok_or_else(|| CliError::usage("tasks continuation-section requires a section name"))?;
    let store = open_store()?;
    let page =
        retrieve_continuation_section(&store, task_id, section, options.offset, limit(options))
            .map_err(CliError::task)?;
    let data = serde_json::to_value(&page).unwrap_or(Value::Null);
    let human = vec![format!(
        "section: {}  returned={}  has_more={}  total_known={:?}",
        page.section, page.returned, page.has_more, page.total_known
    )];
    Ok(("tasks.continuation-section".into(), true, data, human))
}

fn waits_list(options: &Options) -> Result<(String, bool, Value, Vec<String>), CliError> {
    let store = open_store()?;
    let mut waits = Vec::new();
    if let Some(task_id) = &options.task {
        for wait in store.list_waits(task_id).map_err(CliError::task)? {
            waits.push(wait);
        }
    } else {
        let page = store
            .list_tasks(&TaskQuery {
                state: None,
                responsible_agent_id: None,
                parent_task_id: None,
                cursor: None,
                limit: limit(options),
            })
            .map_err(CliError::task)?;
        for task in page.tasks {
            for wait in store.list_waits(&task.id).map_err(CliError::task)? {
                waits.push(wait);
            }
        }
    }
    let state_filter = options.state.as_deref();
    let waits: Vec<_> = waits
        .into_iter()
        .filter(|wait| {
            let state_ok = state_filter.is_none_or(|state| wait.state.code() == state);
            let task_ok = options
                .recipient
                .as_deref()
                .is_none_or(|agent| wait.attempt_agent_id.as_deref() == Some(agent));
            state_ok && task_ok
        })
        .take(limit(options))
        .collect();
    let items: Vec<Value> = waits.iter().map(|wait| json!(wait)).collect();
    let human = waits
        .iter()
        .map(|wait| {
            format!(
                "{}  task={}  state={}  kind={}",
                wait.id,
                wait.task_id,
                wait.state.code(),
                wait.kind.code()
            )
        })
        .collect();
    let data = json!({"waits": items, "count": waits.len(), "limit": limit(options)});
    Ok(("waits.list".into(), true, data, human))
}

fn waits_inspect(options: &Options) -> Result<(String, bool, Value, Vec<String>), CliError> {
    let wait_id = options
        .positional
        .get(1)
        .ok_or_else(|| CliError::usage("waits inspect requires a wait id"))?;
    let store = open_store()?;
    let wait = store
        .load_wait(wait_id)
        .map_err(CliError::task)?
        .ok_or_else(|| CliError::failed("not_found", format!("no wait '{wait_id}'")))?;
    let events = store
        .list_continuation_events(&ContinuationEventQuery {
            recipient: None,
            task_id: None,
            waiting_id: Some(wait_id.clone()),
            delivery_state: None,
            include_fenced: true,
            limit: limit(options),
        })
        .map_err(CliError::task)?;
    let service = WorkplaceOperationalService::new(&store, None, now_unix());
    let detail = service.background_detail(wait_id).map_err(CliError::task)?;
    let data = json!({"wait": wait, "events": events, "detail": detail});
    let human = vec![
        format!("wait: {}  task={}", wait.id, wait.task_id),
        format!("state: {}  kind: {}", wait.state.code(), wait.kind.code()),
        format!("awaited: {}", wait.awaited),
        format!("automatic_observation: {}", wait.automatic_observation),
        format!("events: {}", events.len()),
    ];
    Ok(("waits.inspect".into(), true, data, human))
}

fn wait_registration(
    store: &SqliteTaskStore,
    kind: &str,
    awaited: &str,
    options: &Options,
) -> Result<WaitRegistration, CliError> {
    let task_id = options
        .task
        .clone()
        .or_else(|| options.positional.get(1).cloned())
        .ok_or_else(|| CliError::usage("waits register requires --task <task id>"))?;
    let task = store
        .load_task(&task_id)
        .map_err(CliError::task)?
        .ok_or_else(|| CliError::failed("not_found", format!("no task '{task_id}'")))?;
    let now = now_unix();
    let mut registration = match kind {
        "scheduled_time" => {
            let at = match (options.at, options.after_seconds) {
                (Some(at), _) => at,
                (None, Some(seconds)) if seconds >= 0 => now.saturating_add(seconds),
                _ => {
                    return Err(CliError::usage(
                        "scheduled_time requires --at <unix> or --after-seconds <n>",
                    ));
                }
            };
            WaitRegistration::scheduled_time(&task_id, awaited, at)
        }
        "file_availability" | "file" => {
            let path = options
                .path
                .clone()
                .ok_or_else(|| CliError::usage("file wait requires --path <path>"))?;
            WaitRegistration::file(&task_id, awaited, path)
        }
        "process_exit" | "process" => {
            let pid = options
                .pid
                .ok_or_else(|| CliError::usage("process wait requires --pid <pid>"))?;
            let label = options
                .awaited
                .clone()
                .unwrap_or_else(|| format!("process {pid}"));
            WaitRegistration::process(
                &task_id,
                rc_runtime::durable_tasks::WaitKind::ExternalProcess,
                awaited,
                pid,
                label,
            )
        }
        "task_completion" => {
            let dependency = options.dependency.clone().ok_or_else(|| {
                CliError::usage("task_completion wait requires --dependency <task>")
            })?;
            WaitRegistration::task_completion(&task_id, awaited, dependency)
        }
        "owner_approval" => {
            let decision = options.decision_id.clone().ok_or_else(|| {
                CliError::usage("owner_approval wait requires --decision-id <id>")
            })?;
            WaitRegistration::owner_approval(&task_id, awaited, decision)
        }
        other => {
            return Err(CliError::usage(format!("unsupported wait kind '{other}'")));
        }
    };
    registration.attempt_id = task.current_attempt_id.clone();
    registration.agent_id = task.responsible_agent_id.clone();
    registration.result_destination = registration.agent_id.clone();
    Ok(registration)
}

fn waits_register(options: &Options) -> Result<(String, bool, Value, Vec<String>), CliError> {
    require_confirm(options, "waits register")?;
    let kind = options
        .kind
        .as_deref()
        .ok_or_else(|| CliError::usage("waits register requires --kind <kind>"))?;
    let awaited = options
        .awaited
        .clone()
        .ok_or_else(|| CliError::usage("waits register requires --awaited <text>"))?;
    let store = open_store()?;
    let registration = wait_registration(&store, kind, &awaited, options)?;
    let task_id = registration.task_id.clone();
    let service = TaskWaitService::with_system_clock(store.clone());
    let wait = service.register(registration).map_err(CliError::task)?;
    let _ = store.append_activity(&rc_runtime::durable_tasks::TaskActivityEvent {
        id: 0,
        at: now_unix(),
        task_id: Some(task_id),
        attempt_id: wait.attempt_id.clone(),
        agent_id: wait.attempt_agent_id.clone(),
        kind: "wait_registered_cli".into(),
        confirmed: true,
        summary_code: "workplace.activity.wait_registered".into(),
        detail: format!("wait={}; observer_after_exit=none", wait.id),
    });
    let data = json!({
        "wait": wait,
        "registration": {
            "status": "accepted",
            "wait_id": wait.id,
            "task_id": wait.task_id,
            "task_revision": wait.task_revision,
            "attempt_id": wait.attempt_id,
            "observation_kind": wait.kind.code(),
            "automatic_observation": wait.automatic_observation,
            "observation_active": false,
            "observer_after_exit": "none",
            "next_eligible_check": wait.next_due_at.or(wait.next_check_at),
            "deadline_at": wait.deadline_at,
            "result_destination": wait.result_destination,
            "notification": "durable_continuation_event",
            "model_polling_required": false,
            "automatic_model_resume": false,
            "owner_review_required": wait.resumption_requires_owner,
        }
    });
    let human = vec![
        format!("wait registered: {}", wait.id),
        format!("task: {}  revision: {}", wait.task_id, wait.task_revision),
        "observation_active: false (no observer process after CLI exit)".into(),
        "automatic_model_resume: false  owner_review_required=true when required".into(),
    ];
    Ok(("waits.register".into(), false, data, human))
}

fn waits_stop_observation(
    options: &Options,
) -> Result<(String, bool, Value, Vec<String>), CliError> {
    require_confirm(options, "waits stop-observation")?;
    let wait_id = options
        .positional
        .get(1)
        .ok_or_else(|| CliError::usage("waits stop-observation requires a wait id"))?;
    let store = open_store()?;
    let wait = store
        .stop_wait_observation(wait_id, now_unix())
        .map_err(CliError::task)?;
    let _ = store.append_activity(&rc_runtime::durable_tasks::TaskActivityEvent {
        id: 0,
        at: now_unix(),
        task_id: Some(wait.task_id.clone()),
        attempt_id: wait.attempt_id.clone(),
        agent_id: wait.attempt_agent_id.clone(),
        kind: "wait_observation_stopped_cli".into(),
        confirmed: true,
        summary_code: "workplace.activity.wait_observation_stopped".into(),
        detail: "external_process_terminated=false".into(),
    });
    let data = json!({
        "wait": wait,
        "observation_stopped": true,
        "external_process_terminated": false,
    });
    let human = vec![
        format!("observation stopped for wait {}", wait.id),
        "the external process or operation was not terminated".into(),
    ];
    Ok(("waits.stop-observation".into(), false, data, human))
}

fn event_state_filter(value: Option<&str>) -> Result<Option<ContinuationDeliveryState>, CliError> {
    match value {
        None => Ok(None),
        Some("delivered") => Ok(Some(ContinuationDeliveryState::Delivered)),
        Some("acknowledged") => Ok(Some(ContinuationDeliveryState::Acknowledged)),
        Some("cancelled") => Ok(Some(ContinuationDeliveryState::Cancelled)),
        Some(other) => Err(CliError::usage(format!("unknown event state '{other}'"))),
    }
}

fn events_list(options: &Options) -> Result<(String, bool, Value, Vec<String>), CliError> {
    let store = open_store()?;
    let query = ContinuationEventQuery {
        recipient: options.recipient.clone(),
        task_id: options.task.clone(),
        waiting_id: None,
        delivery_state: event_state_filter(options.state.as_deref())?,
        include_fenced: options.include_fenced,
        limit: limit(options),
    };
    let events = store
        .list_continuation_events(&query)
        .map_err(CliError::task)?;
    let human = events
        .iter()
        .map(|event| {
            format!(
                "{}  task={}  category={}  delivery={}  recipient={}",
                event.id,
                event.task_id,
                event.category.code(),
                event.delivery_state.code(),
                event.recipient
            )
        })
        .collect();
    let data = json!({"events": events, "count": events.len(), "limit": limit(options)});
    Ok(("events.list".into(), true, data, human))
}

fn events_inspect(options: &Options) -> Result<(String, bool, Value, Vec<String>), CliError> {
    let event_id = options
        .positional
        .get(1)
        .ok_or_else(|| CliError::usage("events inspect requires an event id"))?;
    let store = open_store()?;
    let event: ContinuationEventRecord = store
        .load_continuation_event(event_id)
        .map_err(CliError::task)?
        .ok_or_else(|| CliError::failed("not_found", format!("no event '{event_id}'")))?;
    let evidence_root = config_dir().join("task-evidence");
    let review = review_continuation(&store, Some(&evidence_root), event_id, None, now_unix())
        .map_err(CliError::task)?;
    let decisions = store
        .continuation_decisions_for_event(event_id, MAX_DECISIONS_PAGE)
        .unwrap_or_default();
    let human = vec![
        format!("event: {}  task={}", event.id, event.task_id),
        format!(
            "category: {}  outcome: {}",
            event.category.code(),
            event.outcome
        ),
        format!("delivery: {}", event.delivery_state.code()),
        format!(
            "continuation_eligible: {}  blockers: {}",
            review.eligible,
            review
                .blockers
                .iter()
                .map(|block| block.code())
                .collect::<Vec<_>>()
                .join(",")
        ),
        format!("decisions: {}", decisions.len()),
    ];
    let data = json!({
        "event": event,
        "review": review,
        "decisions": decisions,
        "permission_hint": ContinuationBlockCode::PermissionRevoked.message_key(),
    });
    Ok(("events.inspect".into(), true, data, human))
}

fn events_acknowledge(options: &Options) -> Result<(String, bool, Value, Vec<String>), CliError> {
    require_confirm(options, "events acknowledge")?;
    let event_id = options
        .positional
        .get(1)
        .ok_or_else(|| CliError::usage("events acknowledge requires an event id"))?;
    let store = open_store()?;
    let event = store
        .acknowledge_continuation_event(event_id, "cli-owner", now_unix())
        .map_err(CliError::task)?;
    let data = json!({
        "event": event,
        "acknowledgement_only": true,
        "continuation_authorized": false,
    });
    let human = vec![
        format!("acknowledged event {}", event.id),
        "acknowledgement does not authorize continuation".into(),
    ];
    Ok(("events.acknowledge".into(), false, data, human))
}

fn events_cancel(options: &Options) -> Result<(String, bool, Value, Vec<String>), CliError> {
    require_confirm(options, "events cancel")?;
    let event_id = options
        .positional
        .get(1)
        .ok_or_else(|| CliError::usage("events cancel requires an event id"))?;
    let store = open_store()?;
    let event = store
        .cancel_continuation_event(event_id, now_unix())
        .map_err(CliError::task)?;
    let data = json!({
        "event": event,
        "evidence_preserved": true,
        "observation_unchanged": true,
    });
    let human = vec![
        format!("notification cancelled for event {}", event.id),
        "underlying wait, result and evidence are preserved".into(),
    ];
    Ok(("events.cancel".into(), false, data, human))
}
