//! Headless owner CLI for durable consultation rounds (Milestone 2E.7).
//!
//! Opens the profile-bound session database directly; never boots the GUI, never starts
//! inference and never runs an external agent. Read-only commands are passive; every owner
//! state change requires `--confirm`.

use rc_core::audit::AuditLog;
use rc_core::config::config_dir;
use rc_runtime::agent_consultation::{
    AgentConsultationService, CreateRoundRequest, ROUND_OWNER_ID, RoundLimits, RoundMessageKind,
    RoundMessageRequest, RoundMode, RoundOutcome, RoundStance, RoundSubmitRequest,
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
    initiator: Option<String>,
    title: Option<String>,
    question: Option<String>,
    session_ids: Vec<String>,
    owner_participates: bool,
    mode: Option<String>,
    context_refs: Vec<String>,
    evidence_refs: Vec<String>,
    expires_seconds: Option<i64>,
    max_discussion: Option<u32>,
    max_revisions: Option<u32>,
    stance: Option<String>,
    position: Option<String>,
    text: Option<String>,
    in_reply_to: Option<String>,
    kind: Option<String>,
    outcome: Option<String>,
    note: Option<String>,
    reason: Option<String>,
    idempotency_key: Option<String>,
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
            "--owner-participates" => options.owner_participates = true,
            "--initiator" => options.initiator = Some(take_value("--initiator")?),
            "--title" => options.title = Some(take_value("--title")?),
            "--question" => options.question = Some(take_value("--question")?),
            "--session-id" => options.session_ids.push(take_value("--session-id")?),
            "--mode" => options.mode = Some(take_value("--mode")?),
            "--context-ref" => options.context_refs.push(take_value("--context-ref")?),
            "--evidence-ref" => options.evidence_refs.push(take_value("--evidence-ref")?),
            "--stance" => options.stance = Some(take_value("--stance")?),
            "--position" => options.position = Some(take_value("--position")?),
            "--text" => options.text = Some(take_value("--text")?),
            "--in-reply-to" => options.in_reply_to = Some(take_value("--in-reply-to")?),
            "--kind" => options.kind = Some(take_value("--kind")?),
            "--outcome" => options.outcome = Some(take_value("--outcome")?),
            "--note" => options.note = Some(take_value("--note")?),
            "--reason" => options.reason = Some(take_value("--reason")?),
            "--idempotency-key" => {
                options.idempotency_key = Some(take_value("--idempotency-key")?);
            }
            "--expires-seconds" => {
                let value = take_value("--expires-seconds")?;
                options.expires_seconds = Some(
                    value
                        .parse::<i64>()
                        .map_err(|_| CliError::usage("--expires-seconds expects an integer"))?,
                );
            }
            "--max-discussion" => {
                let value = take_value("--max-discussion")?;
                options.max_discussion = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| CliError::usage("--max-discussion expects an integer"))?,
                );
            }
            "--max-revisions" => {
                let value = take_value("--max-revisions")?;
                options.max_revisions = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| CliError::usage("--max-revisions expects an integer"))?,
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
    if first != "consultation-rounds" {
        return None;
    }
    let options = match parse(&args[1..]) {
        Ok(options) => options,
        Err(error) => return Some(report_error("consultation-rounds", &error, false)),
    };
    let subcommand = options.positional.first().cloned().unwrap_or_default();
    let command = format!("consultation-rounds.{subcommand}");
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
            let rounds = service
                .list_owner_rounds(now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = rounds
                .iter()
                .map(|round| {
                    format!(
                        "{}  {}  {}  participants={}  responses={}  sealed={}  {}",
                        round.id,
                        round.state.code(),
                        round.mode.code(),
                        round.participants_total,
                        round.responses_submitted,
                        round.responses_sealed,
                        round.title
                    )
                })
                .collect();
            Ok((true, json!({"rounds": rounds}), lines))
        }
        "inspect" => {
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage("usage: rcommander consultation-rounds inspect <round_id> [--json]")
            })?;
            let service = open_service()?;
            let detail = service
                .owner_round_detail(id, now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?
                .ok_or_else(|| CliError::failed("round_not_found", "Round not found."))?;
            let lines = vec![
                format!(
                    "{}  {}  {}  {}",
                    detail.summary.id,
                    detail.summary.state_code,
                    detail.summary.mode_code,
                    detail.summary.title
                ),
                format!(
                    "participants: {}  responses: {}  sealed: {}",
                    detail.participants.len(),
                    detail.responses.len(),
                    detail.responses_sealed
                ),
                format!(
                    "outcome: {}",
                    detail.summary.outcome_code.as_deref().unwrap_or("none")
                ),
            ];
            Ok((
                true,
                serde_json::to_value(&detail).unwrap_or(json!({})),
                lines,
            ))
        }
        "create" => {
            require_confirm(options)?;
            let title = options
                .title
                .clone()
                .ok_or_else(|| CliError::usage("--title is required"))?;
            let question = options
                .question
                .clone()
                .ok_or_else(|| CliError::usage("--question is required"))?;
            if options.session_ids.is_empty() {
                return Err(CliError::usage(
                    "at least one --session-id is required (repeat for each participant)",
                ));
            }
            let idempotency_key = options
                .idempotency_key
                .clone()
                .ok_or_else(|| CliError::usage("--idempotency-key is required"))?;
            let mode = match options.mode.as_deref().unwrap_or("independent") {
                "independent" => RoundMode::Independent,
                "open" => RoundMode::Open,
                other => {
                    return Err(CliError::usage(format!(
                        "unknown --mode `{other}`; expected independent or open"
                    )));
                }
            };
            let mut limits = RoundLimits::default();
            if let Some(value) = options.max_discussion {
                limits.max_discussion_messages = value;
            }
            if let Some(value) = options.max_revisions {
                limits.max_revisions_per_participant = value;
            }
            let request = CreateRoundRequest {
                initiator_agent_id: options
                    .initiator
                    .clone()
                    .unwrap_or_else(|| ROUND_OWNER_ID.to_string()),
                title,
                question,
                participant_session_ids: options.session_ids.clone(),
                owner_participates: options.owner_participates,
                mode,
                context_refs: options.context_refs.clone(),
                evidence_refs: options.evidence_refs.clone(),
                deadline_in_seconds: options.expires_seconds,
                limits,
                language: Some("en".into()),
                idempotency_key,
            };
            let service = open_service()?;
            let created = service
                .create_round(request, now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![
                format!("round: {}", created["round_id"].as_str().unwrap_or("")),
                format!("state: {}", created["state"].as_str().unwrap_or("")),
                format!(
                    "participants: {}",
                    created["participants"]
                        .as_array()
                        .map(|a| a.len())
                        .unwrap_or(0)
                ),
            ];
            Ok((false, created, lines))
        }
        "disclose" => {
            require_confirm(options)?;
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-rounds disclose <round_id> --confirm [--json]",
                )
            })?;
            let service = open_service()?;
            let result = service
                .disclose_round(id, ROUND_OWNER_ID, now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![format!(
                "round: {}  state: {}",
                result["round_id"].as_str().unwrap_or(""),
                result["state"].as_str().unwrap_or("")
            )];
            Ok((false, result, lines))
        }
        "close" => {
            require_confirm(options)?;
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-rounds close <round_id> --outcome converged|partial_disagreement|unresolved|insufficient_evidence [--note TEXT] --confirm [--json]",
                )
            })?;
            let outcome_code = options
                .outcome
                .as_deref()
                .ok_or_else(|| CliError::usage("--outcome is required"))?;
            let outcome = RoundOutcome::parse(outcome_code).ok_or_else(|| {
                CliError::usage(format!(
                    "unknown --outcome `{outcome_code}`; expected converged, partial_disagreement, unresolved or insufficient_evidence"
                ))
            })?;
            let service = open_service()?;
            let result = service
                .close_round(
                    id,
                    ROUND_OWNER_ID,
                    outcome,
                    options.note.as_deref(),
                    now_unix(),
                )
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![format!(
                "round: {}  state: {}  outcome: {}",
                result["round_id"].as_str().unwrap_or(""),
                result["state"].as_str().unwrap_or(""),
                result["outcome"].as_str().unwrap_or("")
            )];
            Ok((false, result, lines))
        }
        "cancel" => {
            require_confirm(options)?;
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-rounds cancel <round_id> [--reason TEXT] --confirm [--json]",
                )
            })?;
            let service = open_service()?;
            let result = service
                .cancel_round(id, ROUND_OWNER_ID, options.reason.as_deref(), now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![format!(
                "round: {}  state: {}  outcome: none",
                result["round_id"].as_str().unwrap_or(""),
                result["state"].as_str().unwrap_or("")
            )];
            Ok((false, result, lines))
        }
        "expire" => {
            require_confirm(options)?;
            let service = open_service()?;
            let expired = service
                .expire_rounds_due(now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            Ok((
                false,
                json!({"expired": expired}),
                vec![format!("expired: {expired}")],
            ))
        }
        "respond" => {
            require_confirm(options)?;
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-rounds respond <round_id> --text T [--stance answer|uncertain|insufficient_info] [--position LABEL] --idempotency-key K --confirm [--json]",
                )
            })?;
            let stance = match options.stance.as_deref().unwrap_or("answer") {
                "answer" => RoundStance::Answer,
                "uncertain" => RoundStance::Uncertain,
                "insufficient_info" | "insufficient-info" => RoundStance::InsufficientInfo,
                other => {
                    return Err(CliError::usage(format!(
                        "unknown --stance `{other}`; expected answer, uncertain or insufficient_info"
                    )));
                }
            };
            let request = RoundSubmitRequest {
                stance,
                position: options.position.clone(),
                text: options.text.clone().unwrap_or_default(),
                evidence_refs: options.evidence_refs.clone(),
                idempotency_key: options
                    .idempotency_key
                    .clone()
                    .ok_or_else(|| CliError::usage("--idempotency-key is required"))?,
            };
            let service = open_service()?;
            let result = service
                .submit_owner_round_response(id, ROUND_OWNER_ID, request, now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![format!(
                "round: {}  message: {}  stance: {}",
                result["round_id"].as_str().unwrap_or(""),
                result["message_id"].as_str().unwrap_or(""),
                result["stance"].as_str().unwrap_or("")
            )];
            Ok((false, result, lines))
        }
        "message" => {
            require_confirm(options)?;
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-rounds message <round_id> --kind clarify|clarify_reply|challenge|evidence|agree|disagree|revise --text T [--in-reply-to ID] [--stance S] [--position P] --idempotency-key K --confirm [--json]",
                )
            })?;
            let kind_code = options
                .kind
                .as_deref()
                .ok_or_else(|| CliError::usage("--kind is required"))?;
            let kind = match kind_code.trim().replace('-', "_").to_ascii_lowercase().as_str() {
                "revise" | "revision" => RoundMessageKind::Revision,
                other => RoundMessageKind::parse(other).ok_or_else(|| {
                    CliError::usage(format!(
                        "unknown --kind `{kind_code}`; expected clarify, clarify_reply, challenge, evidence, agree, disagree or revise"
                    ))
                })?,
            };
            let stance = match options.stance.as_deref() {
                None => None,
                Some("answer") => Some(RoundStance::Answer),
                Some("uncertain") => Some(RoundStance::Uncertain),
                Some("insufficient_info") | Some("insufficient-info") => {
                    Some(RoundStance::InsufficientInfo)
                }
                Some(other) => {
                    return Err(CliError::usage(format!(
                        "unknown --stance `{other}`; expected answer, uncertain or insufficient_info"
                    )));
                }
            };
            let request = RoundMessageRequest {
                kind,
                text: options.text.clone().unwrap_or_default(),
                in_reply_to: options.in_reply_to.clone(),
                evidence_refs: options.evidence_refs.clone(),
                position: options.position.clone(),
                stance,
                idempotency_key: options
                    .idempotency_key
                    .clone()
                    .ok_or_else(|| CliError::usage("--idempotency-key is required"))?,
            };
            let service = open_service()?;
            let result = service
                .post_owner_round_message(id, ROUND_OWNER_ID, request, now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![format!(
                "round: {}  message: {}  kind: {}",
                result["round_id"].as_str().unwrap_or(""),
                result["message_id"].as_str().unwrap_or(""),
                result["kind"].as_str().unwrap_or("")
            )];
            Ok((false, result, lines))
        }
        "" | "help" => Err(CliError::usage(
            "usage: rcommander consultation-rounds list [--json]\n\
             \x20      rcommander consultation-rounds inspect <round_id> [--json]\n\
             \x20      rcommander consultation-rounds create --title T --question Q --session-id ID [--session-id ID ...] [--owner-participates] [--mode independent|open] [--context-ref R ...] [--evidence-ref R ...] [--expires-seconds N] [--max-discussion N] [--max-revisions N] [--initiator ID] --idempotency-key K --confirm [--json]\n\
             \x20      rcommander consultation-rounds disclose <round_id> --confirm [--json]\n\
             \x20      rcommander consultation-rounds close <round_id> --outcome converged|partial_disagreement|unresolved|insufficient_evidence [--note TEXT] --confirm [--json]\n\
             \x20      rcommander consultation-rounds cancel <round_id> [--reason TEXT] --confirm [--json]\n\
             \x20      rcommander consultation-rounds expire --confirm [--json]\n\
             \x20      rcommander consultation-rounds respond <round_id> --text T [--stance S] [--position LABEL] --idempotency-key K --confirm [--json]\n\
             \x20      rcommander consultation-rounds message <round_id> --kind K --text T [--in-reply-to ID] [--stance S] [--position LABEL] --idempotency-key K --confirm [--json]",
        )),
        other => Err(CliError::usage(format!(
            "unknown consultation-rounds subcommand `{other}`"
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
