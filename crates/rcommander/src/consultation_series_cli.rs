//! Headless owner CLI for iterative consultation series (Milestone 2E.8).
//!
//! Opens the profile-bound session database directly; never boots the GUI, never starts
//! inference and never runs an external agent. Read-only commands are passive; every owner
//! state change requires `--confirm`. Responders act only through the external MCP adapter.

use rc_core::audit::AuditLog;
use rc_core::config::config_dir;
use rc_runtime::agent_consultation::{
    AgentConsultationService, CreateSeriesRequest, FindingCategory, FindingRelationKind,
    PositionEvolution, ROUND_OWNER_ID, RecordPositionRequest, RegisterFindingRequest,
    RelateFindingRequest, ReviewFindingRequest, ReviewOutcome, ReviseFindingRequest, RoundLimits,
    RoundMode, SeriesLimits, StartNextRoundRequest, StructuredResultRequest,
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
    owner_participates: bool,
    initiator: Option<String>,
    title: Option<String>,
    question: Option<String>,
    session_ids: Vec<String>,
    mode: Option<String>,
    context_refs: Vec<String>,
    evidence_refs: Vec<String>,
    deadline_seconds: Option<i64>,
    max_rounds: Option<u32>,
    max_findings: Option<u32>,
    max_findings_per_participant: Option<u32>,
    focus: Option<String>,
    participant_session_ids: Vec<String>,
    snapshot_id: Option<String>,
    section: Option<String>,
    finding_id: Option<String>,
    round_id: Option<String>,
    category: Option<String>,
    description: Option<String>,
    relation: Option<String>,
    from_finding_id: Option<String>,
    to_finding_id: Option<String>,
    related_finding_ids: Vec<String>,
    related_contradictions: Vec<String>,
    outcome: Option<String>,
    explanation: Option<String>,
    evolution: Option<String>,
    previous_position: Option<String>,
    current_position: Option<String>,
    influencing_finding_ids: Vec<String>,
    conclusion: Option<String>,
    supporting_explanation: Option<String>,
    findings: Vec<String>,
    contradictions: Vec<String>,
    missing_information: Vec<String>,
    alternative_hypotheses: Vec<String>,
    questions: Vec<String>,
    uncertainty: Option<String>,
    participant_agent_id: Option<String>,
    idempotency_key: Option<String>,
    note: Option<String>,
    reason: Option<String>,
    language: Option<String>,
    limit: Option<usize>,
    cursor: Option<usize>,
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
            "--owner-participates" => options.owner_participates = true,
            "--initiator" => options.initiator = Some(take_value(args, &mut index, "--initiator")?),
            "--title" => options.title = Some(take_value(args, &mut index, "--title")?),
            "--question" => options.question = Some(take_value(args, &mut index, "--question")?),
            "--session-id" => {
                options
                    .session_ids
                    .push(take_value(args, &mut index, "--session-id")?);
            }
            "--mode" => options.mode = Some(take_value(args, &mut index, "--mode")?),
            "--context-ref" => {
                options
                    .context_refs
                    .push(take_value(args, &mut index, "--context-ref")?);
            }
            "--evidence-ref" => {
                options
                    .evidence_refs
                    .push(take_value(args, &mut index, "--evidence-ref")?);
            }
            "--deadline-seconds" => {
                let value = take_value(args, &mut index, "--deadline-seconds")?;
                options.deadline_seconds = Some(
                    value
                        .parse::<i64>()
                        .map_err(|_| CliError::usage("--deadline-seconds expects an integer"))?,
                );
            }
            "--max-rounds" => {
                let value = take_value(args, &mut index, "--max-rounds")?;
                options.max_rounds = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| CliError::usage("--max-rounds expects an integer"))?,
                );
            }
            "--max-findings" => {
                let value = take_value(args, &mut index, "--max-findings")?;
                options.max_findings = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| CliError::usage("--max-findings expects an integer"))?,
                );
            }
            "--max-findings-per-participant" => {
                let value = take_value(args, &mut index, "--max-findings-per-participant")?;
                options.max_findings_per_participant =
                    Some(value.parse::<u32>().map_err(|_| {
                        CliError::usage("--max-findings-per-participant expects an integer")
                    })?);
            }
            "--focus" => options.focus = Some(take_value(args, &mut index, "--focus")?),
            "--participant-session-id" => {
                options.participant_session_ids.push(take_value(
                    args,
                    &mut index,
                    "--participant-session-id",
                )?);
            }
            "--snapshot-id" => {
                options.snapshot_id = Some(take_value(args, &mut index, "--snapshot-id")?)
            }
            "--section" => options.section = Some(take_value(args, &mut index, "--section")?),
            "--finding-id" => {
                options.finding_id = Some(take_value(args, &mut index, "--finding-id")?)
            }
            "--round-id" => options.round_id = Some(take_value(args, &mut index, "--round-id")?),
            "--category" => options.category = Some(take_value(args, &mut index, "--category")?),
            "--description" => {
                options.description = Some(take_value(args, &mut index, "--description")?)
            }
            "--relation" => options.relation = Some(take_value(args, &mut index, "--relation")?),
            "--from" => options.from_finding_id = Some(take_value(args, &mut index, "--from")?),
            "--to" => options.to_finding_id = Some(take_value(args, &mut index, "--to")?),
            "--related-finding-id" => {
                options.related_finding_ids.push(take_value(
                    args,
                    &mut index,
                    "--related-finding-id",
                )?);
            }
            "--related-contradiction" => {
                options.related_contradictions.push(take_value(
                    args,
                    &mut index,
                    "--related-contradiction",
                )?);
            }
            "--outcome" => options.outcome = Some(take_value(args, &mut index, "--outcome")?),
            "--explanation" => {
                options.explanation = Some(take_value(args, &mut index, "--explanation")?)
            }
            "--evolution" => options.evolution = Some(take_value(args, &mut index, "--evolution")?),
            "--previous-position" => {
                options.previous_position =
                    Some(take_value(args, &mut index, "--previous-position")?)
            }
            "--current-position" => {
                options.current_position = Some(take_value(args, &mut index, "--current-position")?)
            }
            "--influencing-finding-id" => {
                options.influencing_finding_ids.push(take_value(
                    args,
                    &mut index,
                    "--influencing-finding-id",
                )?);
            }
            "--conclusion" => {
                options.conclusion = Some(take_value(args, &mut index, "--conclusion")?)
            }
            "--supporting-explanation" => {
                options.supporting_explanation =
                    Some(take_value(args, &mut index, "--supporting-explanation")?)
            }
            "--finding" => {
                options
                    .findings
                    .push(take_value(args, &mut index, "--finding")?);
            }
            "--contradiction" => {
                options
                    .contradictions
                    .push(take_value(args, &mut index, "--contradiction")?);
            }
            "--missing-information" => {
                options.missing_information.push(take_value(
                    args,
                    &mut index,
                    "--missing-information",
                )?);
            }
            "--alternative-hypothesis" => {
                options.alternative_hypotheses.push(take_value(
                    args,
                    &mut index,
                    "--alternative-hypothesis",
                )?);
            }
            "--question-note" => {
                options
                    .questions
                    .push(take_value(args, &mut index, "--question-note")?);
            }
            "--uncertainty" => {
                options.uncertainty = Some(take_value(args, &mut index, "--uncertainty")?)
            }
            "--participant-agent-id" => {
                options.participant_agent_id =
                    Some(take_value(args, &mut index, "--participant-agent-id")?)
            }
            "--idempotency-key" => {
                options.idempotency_key = Some(take_value(args, &mut index, "--idempotency-key")?)
            }
            "--note" => options.note = Some(take_value(args, &mut index, "--note")?),
            "--reason" => options.reason = Some(take_value(args, &mut index, "--reason")?),
            "--language" => options.language = Some(take_value(args, &mut index, "--language")?),
            "--limit" => {
                let value = take_value(args, &mut index, "--limit")?;
                options.limit = Some(
                    value
                        .parse::<usize>()
                        .map_err(|_| CliError::usage("--limit expects a positive integer"))?,
                );
            }
            "--cursor" => {
                let value = take_value(args, &mut index, "--cursor")?;
                options.cursor = Some(
                    value
                        .parse::<usize>()
                        .map_err(|_| CliError::usage("--cursor expects an integer"))?,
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
    if first != "consultation-series" {
        return None;
    }
    let options = match parse(&args[1..]) {
        Ok(options) => options,
        Err(error) => return Some(report_error("consultation-series", &error, false)),
    };
    let subcommand = options.positional.first().cloned().unwrap_or_default();
    let command = format!("consultation-series.{subcommand}");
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

fn required<'a>(value: &'a Option<String>, flag: &str) -> Result<&'a str, CliError> {
    value
        .as_deref()
        .ok_or_else(|| CliError::usage(format!("{flag} is required")))
}

fn dispatch(subcommand: &str, options: &Options) -> Result<(bool, Value, Vec<String>), CliError> {
    match subcommand {
        "list" => {
            let service = open_service()?;
            let series = service
                .list_owner_series(now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = series
                .iter()
                .map(|summary| {
                    format!(
                        "{}  {}  rounds={}/{}  participants={}  findings={}  {}",
                        summary.series_id,
                        summary.state.code(),
                        summary.rounds_completed,
                        summary.rounds_total,
                        summary.active_participants,
                        summary.findings_active,
                        summary.title
                    )
                })
                .collect();
            Ok((true, json!({"series": series}), lines))
        }
        "inspect" => {
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-series inspect <series_id> [--json]",
                )
            })?;
            let service = open_service()?;
            let detail = service
                .owner_series_detail(id, now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?
                .ok_or_else(|| CliError::failed("series_not_found", "Series not found."))?;
            let lines = vec![
                format!(
                    "{}  {}  {}",
                    detail.summary.series_id,
                    detail.summary.state.code(),
                    detail.summary.title
                ),
                format!(
                    "rounds: {}/{}  participants: {} active, {} withdrawn  findings: {}",
                    detail.summary.rounds_completed,
                    detail.summary.rounds_total,
                    detail.summary.active_participants,
                    detail.summary.withdrawn_participants,
                    detail.findings.len()
                ),
                format!("summary: {}", detail.summary.summary_text),
            ];
            Ok((
                true,
                serde_json::to_value(&detail).unwrap_or(json!({})),
                lines,
            ))
        }
        "summary" => {
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-series summary <series_id> [--json]",
                )
            })?;
            let service = open_service()?;
            let summary = service
                .owner_series_summary(id, now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?
                .ok_or_else(|| CliError::failed("series_not_found", "Series not found."))?;
            let lines = vec![
                format!(
                    "{}  {}  deterministic=true",
                    summary.series_id,
                    summary.state.code()
                ),
                format!(
                    "rounds: {}/{}  findings: {}  incomplete_review: {}  contradictions: {}  missing_evidence: {}",
                    summary.rounds_completed,
                    summary.rounds_total,
                    summary.findings_active,
                    summary.findings_incomplete_review,
                    summary.unresolved_contradictions.len(),
                    summary.missing_evidence.len()
                ),
                format!("summary: {}", summary.summary_text),
            ];
            Ok((
                true,
                serde_json::to_value(&summary).unwrap_or(json!({})),
                lines,
            ))
        }
        "snapshot" => {
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-series snapshot <series_id> [--snapshot-id ID] [--section S] [--finding-id F] [--round-id R] [--cursor N] [--limit N] [--json]",
                )
            })?;
            let service = open_service()?;
            let result = service
                .owner_read_snapshot(
                    id,
                    options.snapshot_id.as_deref(),
                    options.section.as_deref(),
                    options.finding_id.as_deref(),
                    options.round_id.as_deref(),
                    options.cursor.unwrap_or(0),
                    options.limit.unwrap_or(20),
                    now_unix(),
                )
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![format!(
                "snapshot: {} v{}  section={}  items={}/{}  next_cursor={}",
                result["snapshot_id"].as_str().unwrap_or(""),
                result["version"].as_i64().unwrap_or(0),
                result["section"].as_str().unwrap_or(""),
                result["items"].as_array().map(|a| a.len()).unwrap_or(0),
                result["total"].as_i64().unwrap_or(0),
                result["next_cursor"]
                    .as_i64()
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "none".into())
            )];
            Ok((true, result, lines))
        }
        "create" => {
            require_confirm(options)?;
            let title = required(&options.title, "--title")?;
            let question = required(&options.question, "--question")?;
            if options.session_ids.is_empty() {
                return Err(CliError::usage(
                    "at least one --session-id is required (repeat for each participant)",
                ));
            }
            let idempotency_key = required(&options.idempotency_key, "--idempotency-key")?;
            let mode = match options.mode.as_deref().unwrap_or("independent") {
                "independent" => RoundMode::Independent,
                "open" => RoundMode::Open,
                other => {
                    return Err(CliError::usage(format!(
                        "unknown --mode `{other}`; expected independent or open"
                    )));
                }
            };
            let mut round_limits = RoundLimits::default();
            let mut limits = SeriesLimits::default();
            if let Some(value) = options.max_rounds {
                limits.max_rounds = value;
            }
            if let Some(value) = options.max_findings {
                limits.max_findings = value;
            }
            if let Some(value) = options.max_findings_per_participant {
                limits.max_findings_per_participant = value;
            }
            let _ = &mut round_limits;
            let request = CreateSeriesRequest {
                initiator_agent_id: options
                    .initiator
                    .clone()
                    .unwrap_or_else(|| ROUND_OWNER_ID.to_string()),
                title: title.to_string(),
                question: question.to_string(),
                participant_session_ids: options.session_ids.clone(),
                owner_participates: options.owner_participates,
                mode,
                context_refs: options.context_refs.clone(),
                evidence_refs: options.evidence_refs.clone(),
                deadline_in_seconds: options.deadline_seconds,
                round_limits,
                limits,
                language: Some(options.language.clone().unwrap_or_else(|| "en".into())),
                idempotency_key: idempotency_key.to_string(),
            };
            let service = open_service()?;
            let created = service
                .create_series(request, now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![
                format!("series: {}", created["series_id"].as_str().unwrap_or("")),
                format!("round: {}", created["round_id"].as_str().unwrap_or("")),
                format!("state: {}", created["state"].as_str().unwrap_or("")),
            ];
            Ok((false, created, lines))
        }
        "start-next" => {
            require_confirm(options)?;
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-series start-next <series_id> [--focus T] [--deadline-seconds N] [--participant-session-id ID ...] --idempotency-key K --confirm [--json]",
                )
            })?;
            let request = StartNextRoundRequest {
                focus: options.focus.clone(),
                deadline_in_seconds: options.deadline_seconds,
                participant_session_ids: if options.participant_session_ids.is_empty() {
                    None
                } else {
                    Some(options.participant_session_ids.clone())
                },
                idempotency_key: required(&options.idempotency_key, "--idempotency-key")?
                    .to_string(),
            };
            let service = open_service()?;
            let result = service
                .start_next_round(id, ROUND_OWNER_ID, request, now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![
                format!("round: {}", result["round_id"].as_str().unwrap_or("")),
                format!(
                    "round_number: {}",
                    result["round_number"].as_i64().unwrap_or(0)
                ),
                format!(
                    "snapshot: {} v{}",
                    result["snapshot_id"].as_str().unwrap_or(""),
                    result["snapshot_version"].as_i64().unwrap_or(0)
                ),
            ];
            Ok((false, result, lines))
        }
        "disclose" => {
            require_confirm(options)?;
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-series disclose <series_id> <round_id> --confirm [--json]",
                )
            })?;
            let round_id = options.positional.get(2).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-series disclose <series_id> <round_id> --confirm [--json]",
                )
            })?;
            let service = open_service()?;
            let result = service
                .disclose_series_round(id, round_id, ROUND_OWNER_ID, now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![format!(
                "series: {}  round: {}  state: disclosed",
                id,
                result["round_id"].as_str().unwrap_or(round_id)
            )];
            Ok((false, result, lines))
        }
        "register-finding" => {
            require_confirm(options)?;
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-series register-finding <series_id> --round-id R --category C --description D --idempotency-key K --confirm [--json]",
                )
            })?;
            let category_code = options.category.as_deref().unwrap_or("observation");
            let category = FindingCategory::parse(category_code)
                .ok_or_else(|| CliError::usage(format!("unknown --category `{category_code}`")))?;
            let request = RegisterFindingRequest {
                origin_round_id: required(&options.round_id, "--round-id")?.to_string(),
                category,
                description: required(&options.description, "--description")?.to_string(),
                evidence_refs: options.evidence_refs.clone(),
                related_finding_ids: options.related_finding_ids.clone(),
                related_contradictions: options.related_contradictions.clone(),
                idempotency_key: required(&options.idempotency_key, "--idempotency-key")?
                    .to_string(),
            };
            let service = open_service()?;
            let result = service
                .owner_register_finding(id, request, now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![format!(
                "finding: {}  category: {}  revision: {}",
                result["finding_id"].as_str().unwrap_or(""),
                result["category"].as_str().unwrap_or(""),
                result["revision"].as_i64().unwrap_or(0)
            )];
            Ok((false, result, lines))
        }
        "revise-finding" => {
            require_confirm(options)?;
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-series revise-finding <series_id> --finding-id F --category C --description D --idempotency-key K --confirm [--json]",
                )
            })?;
            let category_code = options.category.as_deref().unwrap_or("correction");
            let category = FindingCategory::parse(category_code)
                .ok_or_else(|| CliError::usage(format!("unknown --category `{category_code}`")))?;
            let request = ReviseFindingRequest {
                finding_id: required(&options.finding_id, "--finding-id")?.to_string(),
                category,
                description: required(&options.description, "--description")?.to_string(),
                evidence_refs: options.evidence_refs.clone(),
                idempotency_key: required(&options.idempotency_key, "--idempotency-key")?
                    .to_string(),
            };
            let service = open_service()?;
            let result = service
                .owner_revise_finding(id, request, now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![format!(
                "finding: {}  revision: {}",
                result["finding_id"].as_str().unwrap_or(""),
                result["revision"].as_i64().unwrap_or(0)
            )];
            Ok((false, result, lines))
        }
        "relate-finding" => {
            require_confirm(options)?;
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-series relate-finding <series_id> --from F --to F --relation R --idempotency-key K --confirm [--json]",
                )
            })?;
            let relation_code = required(&options.relation, "--relation")?;
            let relation = FindingRelationKind::parse(relation_code)
                .ok_or_else(|| CliError::usage(format!("unknown --relation `{relation_code}`")))?;
            let request = RelateFindingRequest {
                from_finding_id: required(&options.from_finding_id, "--from")?.to_string(),
                to_finding_id: required(&options.to_finding_id, "--to")?.to_string(),
                relation,
                idempotency_key: required(&options.idempotency_key, "--idempotency-key")?
                    .to_string(),
            };
            let service = open_service()?;
            let result = service
                .owner_relate_finding(id, request, now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            Ok((false, result, vec!["relation recorded".into()]))
        }
        "review-finding" => {
            require_confirm(options)?;
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-series review-finding <series_id> --finding-id F --round-id R --outcome O [--explanation E] --idempotency-key K --confirm [--json]",
                )
            })?;
            let outcome_code = required(&options.outcome, "--outcome")?;
            let outcome = ReviewOutcome::parse(outcome_code)
                .ok_or_else(|| CliError::usage(format!("unknown --outcome `{outcome_code}`")))?;
            let request = ReviewFindingRequest {
                finding_id: required(&options.finding_id, "--finding-id")?.to_string(),
                round_id: required(&options.round_id, "--round-id")?.to_string(),
                outcome,
                explanation: options.explanation.clone(),
                evidence_refs: options.evidence_refs.clone(),
                idempotency_key: required(&options.idempotency_key, "--idempotency-key")?
                    .to_string(),
            };
            let service = open_service()?;
            let result = service
                .owner_review_finding(id, request, now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![format!(
                "finding: {}  round: {}  outcome: {}",
                result["finding_id"].as_str().unwrap_or(""),
                result["round_id"].as_str().unwrap_or(""),
                result["outcome"].as_str().unwrap_or("")
            )];
            Ok((false, result, lines))
        }
        "record-position" => {
            require_confirm(options)?;
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-series record-position <series_id> --round-id R --evolution E [--previous-position P] [--current-position C] --idempotency-key K --confirm [--json]",
                )
            })?;
            let evolution_code = required(&options.evolution, "--evolution")?;
            let evolution = PositionEvolution::parse(evolution_code).ok_or_else(|| {
                CliError::usage(format!("unknown --evolution `{evolution_code}`"))
            })?;
            let request = RecordPositionRequest {
                round_id: required(&options.round_id, "--round-id")?.to_string(),
                evolution,
                previous_position: options.previous_position.clone(),
                current_position: options.current_position.clone(),
                explanation: options.explanation.clone(),
                influencing_finding_ids: options.influencing_finding_ids.clone(),
                idempotency_key: required(&options.idempotency_key, "--idempotency-key")?
                    .to_string(),
            };
            let service = open_service()?;
            let result = service
                .owner_record_position(id, request, now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![format!(
                "participant: {}  round: {}  evolution: {}  previous: {}  current: {}",
                result["participant_id"].as_str().unwrap_or(""),
                result["round_id"].as_str().unwrap_or(""),
                result["evolution"].as_str().unwrap_or(""),
                result["previous_position"].as_str().unwrap_or("none"),
                result["current_position"].as_str().unwrap_or("none")
            )];
            Ok((false, result, lines))
        }
        "structured-result" => {
            require_confirm(options)?;
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-series structured-result <series_id> --round-id R [--conclusion T] ... --idempotency-key K --confirm [--json]",
                )
            })?;
            let request = StructuredResultRequest {
                round_id: required(&options.round_id, "--round-id")?.to_string(),
                conclusion: options.conclusion.clone(),
                supporting_explanation: options.supporting_explanation.clone(),
                findings: options.findings.clone(),
                evidence_refs: options.evidence_refs.clone(),
                contradictions: options.contradictions.clone(),
                missing_information: options.missing_information.clone(),
                alternative_hypotheses: options.alternative_hypotheses.clone(),
                questions: options.questions.clone(),
                uncertainty: options.uncertainty.clone(),
                idempotency_key: required(&options.idempotency_key, "--idempotency-key")?
                    .to_string(),
            };
            let service = open_service()?;
            let result = service
                .owner_submit_structured_result(id, request, now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            Ok((false, result, vec!["structured result recorded".into()]))
        }
        "withdraw" => {
            require_confirm(options)?;
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-series withdraw <series_id> --participant-agent-id ID --confirm [--json]",
                )
            })?;
            let agent_id = required(&options.participant_agent_id, "--participant-agent-id")?;
            let service = open_service()?;
            let result = service
                .owner_withdraw_series_participant(id, agent_id, now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![format!("participant: {}  state: withdrawn", agent_id)];
            Ok((false, result, lines))
        }
        "complete" => {
            require_confirm(options)?;
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-series complete <series_id> [--note TEXT] --confirm [--json]",
                )
            })?;
            let service = open_service()?;
            let result = service
                .complete_series(id, ROUND_OWNER_ID, options.note.as_deref(), now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![format!(
                "series: {}  state: {}",
                result["series_id"].as_str().unwrap_or(""),
                result["state"].as_str().unwrap_or("")
            )];
            Ok((false, result, lines))
        }
        "cancel" => {
            require_confirm(options)?;
            let id = options.positional.get(1).ok_or_else(|| {
                CliError::usage(
                    "usage: rcommander consultation-series cancel <series_id> [--reason TEXT] --confirm [--json]",
                )
            })?;
            let service = open_service()?;
            let result = service
                .cancel_series(id, ROUND_OWNER_ID, options.reason.as_deref(), now_unix())
                .map_err(|error| CliError::failed(error.code(), error.message()))?;
            let lines = vec![format!(
                "series: {}  state: {}",
                result["series_id"].as_str().unwrap_or(""),
                result["state"].as_str().unwrap_or("")
            )];
            Ok((false, result, lines))
        }
        "" | "help" => Err(CliError::usage(
            "usage: rcommander consultation-series list [--json]\n\
             \x20      rcommander consultation-series inspect <series_id> [--json]\n\
             \x20      rcommander consultation-series summary <series_id> [--json]\n\
             \x20      rcommander consultation-series snapshot <series_id> [--snapshot-id ID] [--section S] [--finding-id F] [--round-id R] [--cursor N] [--limit N] [--json]\n\
             \x20      rcommander consultation-series create --title T --question Q --session-id ID ... [--owner-participates] [--mode independent|open] [--max-rounds N] [--max-findings N] --idempotency-key K --confirm [--json]\n\
             \x20      rcommander consultation-series start-next <series_id> [--focus T] [--deadline-seconds N] [--participant-session-id ID ...] --idempotency-key K --confirm [--json]\n\
             \x20      rcommander consultation-series disclose <series_id> <round_id> --confirm [--json]\n\
             \x20      rcommander consultation-series register-finding <series_id> --round-id R --category C --description D --idempotency-key K --confirm [--json]\n\
             \x20      rcommander consultation-series revise-finding <series_id> --finding-id F --category C --description D --idempotency-key K --confirm [--json]\n\
             \x20      rcommander consultation-series relate-finding <series_id> --from F --to F --relation R --idempotency-key K --confirm [--json]\n\
             \x20      rcommander consultation-series review-finding <series_id> --finding-id F --round-id R --outcome O --idempotency-key K --confirm [--json]\n\
             \x20      rcommander consultation-series record-position <series_id> --round-id R --evolution E --idempotency-key K --confirm [--json]\n\
             \x20      rcommander consultation-series structured-result <series_id> --round-id R ... --idempotency-key K --confirm [--json]\n\
             \x20      rcommander consultation-series withdraw <series_id> --participant-agent-id ID --confirm [--json]\n\
             \x20      rcommander consultation-series complete <series_id> [--note TEXT] --confirm [--json]\n\
             \x20      rcommander consultation-series cancel <series_id> [--reason TEXT] --confirm [--json]",
        )),
        other => Err(CliError::usage(format!(
            "unknown consultation-series subcommand `{other}`"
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
