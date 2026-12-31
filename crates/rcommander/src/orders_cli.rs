//! Owner CLI for ORD.1 shared Order workspace.
//!
//! The local owner CLI is the trusted administrator: it may create orders for a named requester
//! and inspect/manage any order, always scoped to the single order addressed. External agents use
//! MCP with authenticated session identity. Mutations require `--confirm`.

use crate::household_runtime;
use rc_core::config::config_dir;
use rc_runtime::durable_tasks::TaskState;
use rc_runtime::orders::{
    AddCommentRequest, AddDecisionRequest, AddIssueRequest, AddTaskDependencyRequest,
    AssignmentChangeRequest, CompleteTaskRequest, CreateOrderRequest, DocumentConflictResolution,
    DocumentTemplateVariant, InviteParticipantRequest, OrderActor, OrderEventQuery, OrderIssueKind,
    OrderIssueStatus, OrderOutcome, OrderRole, OrderService, RecordAdaptationCompatibilityRequest,
    RecordAdaptationFailureRequest, RecordAdaptationImplementationRequest,
    RecordAdaptationTestsRequest, RecordAdaptationVerificationRequest,
    ReviewEvidenceCompatibilityRequest, SubmitTaskRequest, UpdateIssueRequest,
    WriteArtifactRequest,
};
use serde_json::{Value, json};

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
            exit: 2,
        }
    }
    fn failed(code: &str, message: &str) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            exit: 1,
        }
    }
}
impl From<rc_runtime::orders::OrderError> for CliError {
    fn from(error: rc_runtime::orders::OrderError) -> Self {
        Self::failed(error.code(), error.message())
    }
}

#[derive(Default)]
struct Options {
    json: bool,
    confirm: bool,
    order_id: Option<String>,
    title: Option<String>,
    description: Option<String>,
    assignment: Option<String>,
    requester_id: Option<String>,
    acceptance_criteria: Vec<String>,
    principal_id: Option<String>,
    to_principal_id: Option<String>,
    role: Option<String>,
    capabilities: Vec<String>,
    state: Option<String>,
    outcome: Option<String>,
    outcome_note: Option<String>,
    reason: Option<String>,
    note: Option<String>,
    pending_next_step: Option<String>,
    change_id: Option<String>,
    summary: Option<String>,
    task_id: Option<String>,
    parent_task_id: Option<String>,
    responsible_worker_id: Option<String>,
    task_type: Option<String>,
    domain: Option<String>,
    objective: Option<String>,
    kind: Option<String>,
    label: Option<String>,
    location_ref: Option<String>,
    digest: Option<String>,
    artifact_id: Option<String>,
    artifact_path: Option<String>,
    artifact_revision: Option<u32>,
    from_revision: Option<u32>,
    to_revision: Option<u32>,
    path: Option<String>,
    content: Option<String>,
    content_file: Option<String>,
    line: Option<u32>,
    column: Option<u32>,
    body: Option<String>,
    alternatives: Option<String>,
    unresolved: Option<String>,
    expected_revision: Option<u64>,
    expected_order_revision: Option<u64>,
    after_seq: i64,
    limit: Option<usize>,
    size_bytes: Option<u64>,
    document_key: Option<String>,
    section: Option<String>,
    conflict_id: Option<String>,
    resolution: Option<String>,
    template_variant: Option<String>,
    block_id: Option<String>,
    max_bytes: Option<usize>,
    issue_id: Option<String>,
    owner_id: Option<String>,
    what_attempted: Option<String>,
    prevents_progress: Option<String>,
    evidence: Option<String>,
    assistance_needed: Option<String>,
    clear_owner: bool,
    compatible: Option<bool>,
    target_revision: Option<u32>,
    depends_on: Option<String>,
    seq: Option<i64>,
    next_repair: Option<String>,
    verification_code: Option<String>,
    test_refs: Vec<String>,
    verification_refs: Vec<String>,
    tests_passed: Vec<String>,
    artifact_paths: Vec<String>,
    evidence_refs: Vec<String>,
    evidence_id: Option<String>,
    rationale: Option<String>,
    positional: Vec<String>,
}

fn next_value(args: &[String], index: &mut usize, label: &str) -> Result<String, CliError> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| CliError::usage(format!("missing value for {label}")))
}

fn parse(args: &[String]) -> Result<Options, CliError> {
    let mut o = Options::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].clone();
        let mut v = |label: &str| next_value(args, &mut i, label);
        match arg.as_str() {
            "--json" => o.json = true,
            "--confirm" => o.confirm = true,
            "--order-id" | "--order" => o.order_id = Some(v("--order")?),
            "--title" => o.title = Some(v("--title")?),
            "--description" => o.description = Some(v("--description")?),
            "--assignment" => o.assignment = Some(v("--assignment")?),
            "--requester" | "--requester-id" => o.requester_id = Some(v("--requester")?),
            "--acceptance" => o.acceptance_criteria.push(v("--acceptance")?),
            "--principal" | "--principal-id" => o.principal_id = Some(v("--principal")?),
            "--to" | "--to-principal" | "--to-principal-id" => o.to_principal_id = Some(v("--to")?),
            "--role" => o.role = Some(v("--role")?),
            "--capability" => o.capabilities.push(v("--capability")?),
            "--state" => o.state = Some(v("--state")?),
            "--outcome" => o.outcome = Some(v("--outcome")?),
            "--outcome-note" => o.outcome_note = Some(v("--outcome-note")?),
            "--reason" => o.reason = Some(v("--reason")?),
            "--note" => o.note = Some(v("--note")?),
            "--next-step" | "--pending-next-step" => o.pending_next_step = Some(v("--next-step")?),
            "--change-id" => o.change_id = Some(v("--change-id")?),
            "--summary" => o.summary = Some(v("--summary")?),
            "--task-id" => o.task_id = Some(v("--task-id")?),
            "--parent" | "--parent-task" => o.parent_task_id = Some(v("--parent")?),
            "--worker" | "--responsible-worker" => o.responsible_worker_id = Some(v("--worker")?),
            "--task-type" => o.task_type = Some(v("--task-type")?),
            "--domain" => o.domain = Some(v("--domain")?),
            "--objective" => o.objective = Some(v("--objective")?),
            "--kind" => o.kind = Some(v("--kind")?),
            "--label" => o.label = Some(v("--label")?),
            "--location" | "--location-ref" => o.location_ref = Some(v("--location")?),
            "--digest" => o.digest = Some(v("--digest")?),
            "--artifact-id" => o.artifact_id = Some(v("--artifact-id")?),
            "--artifact-path" => {
                let value = v("--artifact-path")?;
                o.artifact_path = Some(value.clone());
                o.artifact_paths.push(value);
            }
            "--artifact-revision" => {
                o.artifact_revision = Some(
                    v("--artifact-revision")?
                        .parse()
                        .map_err(|_| CliError::usage("integer"))?,
                )
            }
            "--from" | "--from-revision" => {
                o.from_revision = Some(
                    v("--from")?
                        .parse()
                        .map_err(|_| CliError::usage("integer"))?,
                )
            }
            "--to-revision" => {
                o.to_revision = Some(
                    v("--to-revision")?
                        .parse()
                        .map_err(|_| CliError::usage("integer"))?,
                )
            }
            "--path" => o.path = Some(v("--path")?),
            "--content" => o.content = Some(v("--content")?),
            "--content-file" => o.content_file = Some(v("--content-file")?),
            "--line" => {
                o.line = Some(
                    v("--line")?
                        .parse()
                        .map_err(|_| CliError::usage("integer"))?,
                )
            }
            "--column" => {
                o.column = Some(
                    v("--column")?
                        .parse()
                        .map_err(|_| CliError::usage("integer"))?,
                )
            }
            "--body" => o.body = Some(v("--body")?),
            "--alternatives" => o.alternatives = Some(v("--alternatives")?),
            "--unresolved" => o.unresolved = Some(v("--unresolved")?),
            "--expected-revision" => {
                o.expected_revision = Some(
                    v("--expected-revision")?
                        .parse()
                        .map_err(|_| CliError::usage("integer"))?,
                )
            }
            "--expected-order-revision" => {
                o.expected_order_revision = Some(
                    v("--expected-order-revision")?
                        .parse()
                        .map_err(|_| CliError::usage("integer"))?,
                )
            }
            "--after-seq" => {
                o.after_seq = v("--after-seq")?
                    .parse()
                    .map_err(|_| CliError::usage("integer"))?
            }
            "--limit" => {
                o.limit = Some(
                    v("--limit")?
                        .parse()
                        .map_err(|_| CliError::usage("integer"))?,
                )
            }
            "--size" | "--size-bytes" => {
                o.size_bytes = Some(
                    v("--size")?
                        .parse()
                        .map_err(|_| CliError::usage("integer"))?,
                )
            }
            "--doc-key" | "--document-key" => o.document_key = Some(v("--doc-key")?),
            "--section" => o.section = Some(v("--section")?),
            "--conflict-id" => o.conflict_id = Some(v("--conflict-id")?),
            "--resolution" => o.resolution = Some(v("--resolution")?),
            "--template-variant" => o.template_variant = Some(v("--template-variant")?),
            "--block-id" => o.block_id = Some(v("--block-id")?),
            "--max-bytes" => {
                o.max_bytes = Some(
                    v("--max-bytes")?
                        .parse()
                        .map_err(|_| CliError::usage("integer"))?,
                )
            }
            "--issue-id" => o.issue_id = Some(v("--issue-id")?),
            "--owner-id" => o.owner_id = Some(v("--owner-id")?),
            "--what-attempted" => o.what_attempted = Some(v("--what-attempted")?),
            "--prevents-progress" => o.prevents_progress = Some(v("--prevents-progress")?),
            "--evidence" => o.evidence = Some(v("--evidence")?),
            "--assistance-needed" => o.assistance_needed = Some(v("--assistance-needed")?),
            "--clear-owner" => o.clear_owner = true,
            "--compatible" => o.compatible = Some(true),
            "--incompatible" => o.compatible = Some(false),
            "--target-revision" => {
                o.target_revision = Some(
                    v("--target-revision")?
                        .parse()
                        .map_err(|_| CliError::usage("integer"))?,
                )
            }
            "--depends-on" => o.depends_on = Some(v("--depends-on")?),
            "--seq" => {
                o.seq = Some(
                    v("--seq")?
                        .parse()
                        .map_err(|_| CliError::usage("integer"))?,
                )
            }
            "--next-repair" => o.next_repair = Some(v("--next-repair")?),
            "--verification-code" => o.verification_code = Some(v("--verification-code")?),
            "--test-ref" => o.test_refs.push(v("--test-ref")?),
            "--verification-ref" => o.verification_refs.push(v("--verification-ref")?),
            "--test-passed" => o.tests_passed.push(v("--test-passed")?),
            "--evidence-ref" => o.evidence_refs.push(v("--evidence-ref")?),
            "--evidence-id" => o.evidence_id = Some(v("--evidence-id")?),
            "--rationale" => o.rationale = Some(v("--rationale")?),
            other if other.starts_with("--") => {
                return Err(CliError::usage(format!("unknown option `{other}`")));
            }
            other => o.positional.push(other.to_string()),
        }
        i += 1;
    }
    Ok(o)
}

fn need_confirm(o: &Options, action: &str) -> Result<(), CliError> {
    if o.confirm {
        Ok(())
    } else {
        Err(CliError::usage(format!(
            "{action} changes durable order state and requires --confirm"
        )))
    }
}

fn order_id_of(o: &Options) -> Result<String, CliError> {
    o.order_id
        .clone()
        .or_else(|| o.positional.first().cloned())
        .ok_or_else(|| CliError::usage("order id is required"))
}

fn print_error(error: &CliError, json_output: bool) -> i32 {
    if json_output {
        println!(
            "{}",
            json!({"ok": false, "error": {"code": error.code, "message": error.message}})
        );
    } else {
        eprintln!("orders: {}: {}", error.code, error.message);
    }
    error.exit
}

fn open_service() -> Result<OrderService, CliError> {
    let dir = config_dir();
    let (store, _) = household_runtime::open_host_store(&dir)
        .map_err(|error| CliError::failed(error.code(), error.message()))?;
    Ok(OrderService::new(store, dir.join("orders")))
}

fn emit(value: Value) -> i32 {
    println!(
        "{}",
        serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into())
    );
    0
}

pub fn run(args: &[String]) -> Option<i32> {
    if args.first().map(String::as_str) != Some("orders") {
        return None;
    }
    let rest = &args[1..];
    let flags = [
        "--json",
        "--confirm",
        "--clear-owner",
        "--compatible",
        "--incompatible",
    ];
    let mut command: Option<String> = None;
    let mut tokens: Vec<String> = Vec::new();
    let mut index = 0;
    while index < rest.len() {
        let token = &rest[index];
        if token.starts_with("--") {
            tokens.push(token.clone());
            if !flags.contains(&token.as_str()) && index + 1 < rest.len() {
                index += 1;
                tokens.push(rest[index].clone());
            }
        } else if command.is_none() {
            command = Some(token.clone());
        } else {
            tokens.push(token.clone());
        }
        index += 1;
    }
    let command = command.unwrap_or_else(|| "help".into());
    let options = match parse(&tokens) {
        Ok(options) => options,
        Err(error) => return Some(print_error(&error, false)),
    };
    let json_output = options.json;
    if matches!(command.as_str(), "help" | "--help" | "-h") {
        println!(
            "usage: rcommander orders [--json] [--confirm] <command>\n  list | create | show <order> | events <order> | ack <order> <seq> | export <order>\n  activate|pause|resume|complete|cancel <order> | technical-failure <order>\n  invite <order> --principal <id> --role worker|observer|requester | remove <order> --principal <id>\n  request-change <order> | accept-change <order> <change-id> | reject-change <order> <change-id>\n  artifacts <order> | read <order> <path|art:id> [--revision N] | write <order> <path> --content ... --expected-revision N\n  diff <order> <artifact> [--from N --to N] | comment <order> --body ... | comments <order> | decision <order>\n  tasks <order> | task-submit <order> | task-transition <order> <task-id> --state S --expected-task-revision N\n  task-evidence <order> <task-id> | checkpoint|handoff|takeover <order>\n  docs <order> | doc-read <order> <doc-key> [--section S] | doc-create <order> <doc-key> [--template-variant V]\n  doc-write <order> <doc-key> --content ... --expected-revision N | doc-sync <order> [doc-key]\n  doc-remove <order> <doc-key> | doc-resolve <order> <doc-key> <conflict-id> --resolution accept_generated|keep_manual\n  doc-reset-block <order> <doc-key> <block-id> --expected-revision N | doc-upgrade <order> <doc-key> --expected-revision N\n  handover-brief <order> [--max-bytes N] | issues <order> | issue-add <order> --kind question|blocker --title ... --body ...\n  issue-update <order> <issue-id> --expected-revision N ... | issue-status <order> <issue-id> --state S --expected-revision N [--note ...]\n  deliver-events <order> [--after-seq N] [--limit N] | mark-delivered <order> <seq> | delivery-status <order>\n  impact <order> <change-id> | assess-change|withdraw-change <order> <change-id> [--note ...]\n  adapt-tests|adapt-implement|adapt-compat <order> <change-id> --summary ... (refs options) | adapt-verify <order> <change-id> --summary ...\n  adapt-fail <order> <change-id> --summary ... --next-repair ...\n  task-depend <order> <task-id> --depends-on <task-id> | task-complete <order> <task-id> --summary ... --evidence-ref ID --expected-revision N\n  task-write <order> <task-id> <path> --content ... --expected-revision N | evidence-compat <order> <evidence-id> --compatible|--incompatible --rationale ...\nMutations require --confirm except event read/delivery cursors. JSON output is always used."
        );
        return Some(0);
    }
    let service = match open_service() {
        Ok(service) => service,
        Err(error) => return Some(print_error(&error, json_output)),
    };
    match execute(&service, &command, &options) {
        Ok(value) => Some(emit(value)),
        Err(error) => Some(print_error(&error, json_output)),
    }
}

fn execute(service: &OrderService, command: &str, o: &Options) -> Result<Value, CliError> {
    let actor = OrderActor::owner();
    let now = chrono::Local::now().timestamp();
    let result = match command {
        "list" => json!({"ok": true, "data": service.list_orders(&actor)?}),
        "create" => {
            need_confirm(o, "orders create")?;
            let detail = service.create_order(
                &actor,
                CreateOrderRequest {
                    requester_id: o.requester_id.clone(),
                    title: o
                        .title
                        .clone()
                        .ok_or_else(|| CliError::usage("--title is required"))?,
                    description: o.description.clone().unwrap_or_default(),
                    assignment: o
                        .assignment
                        .clone()
                        .ok_or_else(|| CliError::usage("--assignment is required"))?,
                    acceptance_criteria: o.acceptance_criteria.clone(),
                },
                now,
            )?;
            json!({"ok": true, "data": detail})
        }
        "show" => {
            let id = order_id_of(o)?;
            json!({"ok": true, "data": service.get_order(&actor, &id)?})
        }
        "events" => {
            let id = order_id_of(o)?;
            let page = service.events(
                &actor,
                &id,
                &OrderEventQuery {
                    after_seq: o.after_seq,
                    limit: o.limit,
                },
            )?;
            json!({"ok": true, "data": page})
        }
        "ack" | "ack-events" => {
            let id = order_id_of(o)?;
            let seq: i64 = o
                .positional
                .get(1)
                .ok_or_else(|| CliError::usage("ack requires <order> <seq>"))?
                .parse()
                .map_err(|_| CliError::usage("seq must be an integer"))?;
            json!({"ok": true, "data": {"acknowledged_seq": service.acknowledge_events(&actor, &id, seq, now)?}})
        }
        "export" => {
            let id = order_id_of(o)?;
            json!({"ok": true, "data": service.export_order(&actor, &id, now)?})
        }
        "activate" => {
            need_confirm(o, "orders activate")?;
            json!({"ok": true, "data": service.activate_order(&actor, &order_id_of(o)?, now)?})
        }
        "pause" => {
            need_confirm(o, "orders pause")?;
            json!({"ok": true, "data": service.pause_order(&actor, &order_id_of(o)?, o.note.clone().or_else(|| o.reason.clone()), now)?})
        }
        "resume" => {
            need_confirm(o, "orders resume")?;
            json!({"ok": true, "data": service.resume_order(&actor, &order_id_of(o)?, o.note.clone().or_else(|| o.reason.clone()), now)?})
        }
        "complete" => {
            need_confirm(o, "orders complete")?;
            let outcome = OrderOutcome::parse(
                o.outcome
                    .as_deref()
                    .ok_or_else(|| CliError::usage("--outcome is required"))?,
            )
            .ok_or_else(|| CliError::usage("unknown outcome"))?;
            json!({"ok": true, "data": service.complete_order(&actor, &order_id_of(o)?, outcome, o.outcome_note.clone().or_else(|| o.note.clone()), now)?})
        }
        "cancel" => {
            need_confirm(o, "orders cancel")?;
            let reason = o
                .reason
                .clone()
                .or_else(|| o.note.clone())
                .ok_or_else(|| CliError::usage("--reason is required"))?;
            json!({"ok": true, "data": service.cancel_order(&actor, &order_id_of(o)?, reason, now)?})
        }
        "technical-failure" => {
            need_confirm(o, "orders technical-failure")?;
            let summary = o
                .summary
                .clone()
                .or_else(|| o.note.clone())
                .or_else(|| o.body.clone())
                .ok_or_else(|| CliError::usage("--summary is required"))?;
            let id = order_id_of(o)?;
            let task_id = o.task_id.clone().or_else(|| o.positional.get(1).cloned());
            json!({"ok": true, "data": service.record_technical_failure(&actor, &id, summary, task_id, now)?})
        }
        "invite" => {
            need_confirm(o, "orders invite")?;
            let principal = o
                .principal_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("--principal is required"))?;
            let role = OrderRole::parse(
                o.role
                    .as_deref()
                    .ok_or_else(|| CliError::usage("--role is required"))?,
            )
            .ok_or_else(|| CliError::usage("unknown role"))?;
            let capabilities = if o.capabilities.is_empty() {
                None
            } else {
                Some(
                    o.capabilities
                        .iter()
                        .map(|code| {
                            rc_runtime::orders::OrderCapability::parse(code).ok_or_else(|| {
                                CliError::usage(format!("unknown capability `{code}`"))
                            })
                        })
                        .collect::<Result<Vec<_>, _>>()?,
                )
            };
            json!({"ok": true, "data": service.invite_participant(&actor, &order_id_of(o)?, InviteParticipantRequest { principal_id: principal, role, capabilities }, now)?})
        }
        "remove" | "remove-participant" => {
            need_confirm(o, "orders remove")?;
            let principal = o
                .principal_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("--principal is required"))?;
            json!({"ok": true, "data": service.remove_participant(&actor, &order_id_of(o)?, &principal, now)?})
        }
        "request-change" => {
            need_confirm(o, "orders request-change")?;
            let change = service.request_assignment_change(
                &actor,
                &order_id_of(o)?,
                AssignmentChangeRequest {
                    title: o
                        .title
                        .clone()
                        .ok_or_else(|| CliError::usage("--title is required"))?,
                    description: o.description.clone().unwrap_or_default(),
                    assignment: o
                        .assignment
                        .clone()
                        .ok_or_else(|| CliError::usage("--assignment is required"))?,
                    reason: o
                        .reason
                        .clone()
                        .ok_or_else(|| CliError::usage("--reason is required"))?,
                    acceptance_criteria: if o.acceptance_criteria.is_empty() {
                        None
                    } else {
                        Some(o.acceptance_criteria.clone())
                    },
                },
                now,
            )?;
            json!({"ok": true, "data": change})
        }
        "accept-change" => {
            need_confirm(o, "orders accept-change")?;
            let id = order_id_of(o)?;
            let change_id = o
                .change_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("change id is required"))?;
            json!({"ok": true, "data": service.accept_assignment_change(&actor, &id, &change_id, o.expected_order_revision, now)?})
        }
        "reject-change" => {
            need_confirm(o, "orders reject-change")?;
            let id = order_id_of(o)?;
            let change_id = o
                .change_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("change id is required"))?;
            json!({"ok": true, "data": service.reject_assignment_change(&actor, &id, &change_id, o.note.clone().or_else(|| o.reason.clone()), now)?})
        }
        "artifacts" | "artifact-list" => {
            json!({"ok": true, "data": service.list_artifacts(&actor, &order_id_of(o)?)?})
        }
        "read" | "artifact-read" => {
            let id = order_id_of(o)?;
            let reference = o
                .path
                .clone()
                .or_else(|| o.artifact_id.clone())
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("artifact path or id is required"))?;
            json!({"ok": true, "data": service.read_artifact(&actor, &id, &reference, o.artifact_revision.or(o.from_revision), now)?})
        }
        "write" | "artifact-write" => {
            need_confirm(o, "orders write")?;
            let id = order_id_of(o)?;
            let path = o
                .path
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("artifact path is required"))?;
            let content = if let Some(file) = &o.content_file {
                let metadata = std::fs::metadata(file)
                    .map_err(|_| CliError::usage("content file is unavailable"))?;
                if metadata.len() > 512 * 1024 {
                    return Err(CliError::usage(
                        "content file exceeds the 512 KiB artifact text limit",
                    ));
                }
                std::fs::read_to_string(file)
                    .map_err(|_| CliError::usage("content file must be UTF-8 text"))?
            } else {
                o.content
                    .clone()
                    .ok_or_else(|| CliError::usage("--content or --content-file is required"))?
            };
            let expected = o
                .expected_revision
                .ok_or_else(|| CliError::usage("--expected-revision is required (0 creates)"))?;
            json!({"ok": true, "data": service.write_artifact(&actor, &id, WriteArtifactRequest { path, content, expected_revision: expected, summary: o.summary.clone() }, now)?})
        }
        "diff" | "artifact-diff" => {
            let id = order_id_of(o)?;
            let reference = o
                .artifact_id
                .clone()
                .or_else(|| o.path.clone())
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("artifact reference is required"))?;
            json!({"ok": true, "data": service.diff_artifact(&actor, &id, &reference, o.from_revision, o.to_revision)?})
        }
        "comment" | "comment-add" => {
            need_confirm(o, "orders comment")?;
            let id = order_id_of(o)?;
            let body = o
                .body
                .clone()
                .ok_or_else(|| CliError::usage("--body is required"))?;
            json!({"ok": true, "data": service.add_comment(&actor, &id, AddCommentRequest { artifact_id: o.artifact_id.clone(), artifact_path: o.artifact_path.clone().or_else(|| o.path.clone()), artifact_revision: o.artifact_revision, line: o.line, column: o.column, body }, now)?})
        }
        "comments" | "comment-list" => {
            json!({"ok": true, "data": service.list_comments(&actor, &order_id_of(o)?)?})
        }
        "decision" | "decision-add" => {
            need_confirm(o, "orders decision")?;
            json!({"ok": true, "data": service.add_decision(&actor, &order_id_of(o)?, AddDecisionRequest { title: o.title.clone().ok_or_else(|| CliError::usage("--title is required"))?, body: o.body.clone().ok_or_else(|| CliError::usage("--body is required"))?, alternatives: o.alternatives.clone(), unresolved: o.unresolved.clone() }, now)?})
        }
        "tasks" | "task-list" => {
            json!({"ok": true, "data": service.list_tasks(&actor, &order_id_of(o)?)?})
        }
        "task-submit" => {
            need_confirm(o, "orders task-submit")?;
            let id = order_id_of(o)?;
            json!({"ok": true, "data": service.submit_task(&actor, &id, SubmitTaskRequest { title: o.title.clone().ok_or_else(|| CliError::usage("--title is required"))?, objective: o.objective.clone().ok_or_else(|| CliError::usage("--objective is required"))?, task_type: o.task_type.clone(), domain: o.domain.clone(), responsible_worker_id: o.responsible_worker_id.clone(), parent_task_id: o.parent_task_id.clone() }, now)?})
        }
        "task-transition" => {
            need_confirm(o, "orders task-transition")?;
            let id = order_id_of(o)?;
            let task_id = o
                .task_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("task id is required"))?;
            let state = TaskState::from_code(
                o.state
                    .as_deref()
                    .ok_or_else(|| CliError::usage("--state is required"))?,
            )
            .ok_or_else(|| CliError::usage("unknown task state"))?;
            let expected = o
                .expected_revision
                .or(o.expected_order_revision)
                .ok_or_else(|| CliError::usage("--expected-revision is required"))?;
            json!({"ok": true, "data": service.transition_task(&actor, &id, &task_id, expected, state, o.note.clone().or_else(|| o.summary.clone()), now)?})
        }
        "task-evidence" => {
            need_confirm(o, "orders task-evidence")?;
            let id = order_id_of(o)?;
            let task_id = o
                .task_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("task id is required"))?;
            json!({"ok": true, "data": service.record_task_evidence(&actor, &id, &task_id, rc_runtime::orders::RecordTaskEvidenceRequest { kind: o.kind.clone().ok_or_else(|| CliError::usage("--kind is required"))?, label: o.label.clone().ok_or_else(|| CliError::usage("--label is required"))?, summary: o.summary.clone(), location_ref: o.location_ref.clone(), digest: o.digest.clone(), size_bytes: o.size_bytes }, now)?})
        }
        "checkpoint" => {
            need_confirm(o, "orders checkpoint")?;
            let note = o
                .note
                .clone()
                .or_else(|| o.summary.clone())
                .ok_or_else(|| CliError::usage("--note is required"))?;
            json!({"ok": true, "data": service.checkpoint(&actor, &order_id_of(o)?, note, o.pending_next_step.clone(), now)?})
        }
        "handoff" => {
            need_confirm(o, "orders handoff")?;
            let id = order_id_of(o)?;
            let to = o
                .to_principal_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("--to <principal> is required"))?;
            let note = o
                .note
                .clone()
                .ok_or_else(|| CliError::usage("--note is required"))?;
            json!({"ok": true, "data": service.handoff(&actor, &id, &to, note, o.pending_next_step.clone(), now)?})
        }
        "takeover" => {
            need_confirm(o, "orders takeover")?;
            let note = o
                .note
                .clone()
                .ok_or_else(|| CliError::usage("--note is required"))?;
            json!({"ok": true, "data": service.takeover(&actor, &order_id_of(o)?, note, o.pending_next_step.clone(), now)?})
        }
        "docs" | "doc-list" | "document-list" => {
            json!({"ok": true, "data": service.list_documents(&actor, &order_id_of(o)?)?})
        }
        "doc-read" | "document-read" => {
            let id = order_id_of(o)?;
            let key = o
                .document_key
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("document key is required"))?;
            json!({"ok": true, "data": service.read_document(&actor, &id, &key, o.section.as_deref(), now)?})
        }
        "doc-create" | "document-create" => {
            need_confirm(o, "orders doc-create")?;
            let id = order_id_of(o)?;
            let key = o
                .document_key
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("document key is required"))?;
            let variant = match o.template_variant.as_deref() {
                Some(value) => Some(
                    DocumentTemplateVariant::parse(value)
                        .ok_or_else(|| CliError::usage("unknown template variant"))?,
                ),
                None => None,
            };
            json!({"ok": true, "data": service.create_document(&actor, &id, &key, variant, now)?})
        }
        "doc-write" | "document-write" => {
            need_confirm(o, "orders doc-write")?;
            let id = order_id_of(o)?;
            let key = o
                .document_key
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("document key is required"))?;
            let content = if let Some(file) = &o.content_file {
                let metadata = std::fs::metadata(file)
                    .map_err(|_| CliError::usage("content file is unavailable"))?;
                if metadata.len() > 512 * 1024 {
                    return Err(CliError::usage(
                        "content file exceeds the 512 KiB document text limit",
                    ));
                }
                std::fs::read_to_string(file)
                    .map_err(|_| CliError::usage("content file must be UTF-8 text"))?
            } else {
                o.content
                    .clone()
                    .ok_or_else(|| CliError::usage("--content or --content-file is required"))?
            };
            let expected = o
                .expected_revision
                .ok_or_else(|| CliError::usage("--expected-revision is required"))?;
            json!({"ok": true, "data": service.write_document(&actor, &id, &key, &content, expected, o.summary.clone(), now)?})
        }
        "doc-sync" | "document-sync" => {
            need_confirm(o, "orders doc-sync")?;
            let id = order_id_of(o)?;
            if let Some(key) = o
                .document_key
                .clone()
                .or_else(|| o.positional.get(1).cloned())
            {
                json!({"ok": true, "data": service.sync_document(&actor, &id, &key, now)?})
            } else {
                json!({"ok": true, "data": service.sync_documents(&actor, &id, now)?})
            }
        }
        "doc-remove" | "document-remove" => {
            need_confirm(o, "orders doc-remove")?;
            let id = order_id_of(o)?;
            let key = o
                .document_key
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("document key is required"))?;
            json!({"ok": true, "data": service.remove_document(&actor, &id, &key, o.reason.clone(), now)?})
        }
        "doc-resolve" | "document-resolve-conflict" => {
            need_confirm(o, "orders doc-resolve")?;
            let id = order_id_of(o)?;
            let key = o
                .document_key
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("document key is required"))?;
            let conflict_id = o
                .conflict_id
                .clone()
                .or_else(|| o.positional.get(2).cloned())
                .ok_or_else(|| CliError::usage("conflict id is required"))?;
            let resolution = DocumentConflictResolution::parse(
                o.resolution
                    .as_deref()
                    .ok_or_else(|| CliError::usage("--resolution is required"))?,
            )
            .ok_or_else(|| CliError::usage("resolution must be accept_generated or keep_manual"))?;
            json!({"ok": true, "data": service.resolve_document_conflict(&actor, &id, &key, &conflict_id, resolution, now)?})
        }
        "doc-reset-block" | "document-reset-block" => {
            need_confirm(o, "orders doc-reset-block")?;
            let id = order_id_of(o)?;
            let key = o
                .document_key
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("document key is required"))?;
            let block_id = o
                .block_id
                .clone()
                .or_else(|| o.positional.get(2).cloned())
                .ok_or_else(|| CliError::usage("block id is required"))?;
            let expected = o
                .expected_revision
                .ok_or_else(|| CliError::usage("--expected-revision is required"))?;
            json!({"ok": true, "data": service.reset_document_block(&actor, &id, &key, &block_id, expected, now)?})
        }
        "doc-upgrade" | "document-upgrade-template" => {
            need_confirm(o, "orders doc-upgrade")?;
            let id = order_id_of(o)?;
            let key = o
                .document_key
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("document key is required"))?;
            let expected = o
                .expected_revision
                .ok_or_else(|| CliError::usage("--expected-revision is required"))?;
            json!({"ok": true, "data": service.upgrade_document_template(&actor, &id, &key, expected, now)?})
        }
        "handover-brief" | "document-handover" => {
            let id = order_id_of(o)?;
            json!({"ok": true, "data": service.document_handover_brief(&actor, &id, o.max_bytes, now)?})
        }
        "issues" | "issue-list" => {
            json!({"ok": true, "data": service.list_issues(&actor, &order_id_of(o)?)?})
        }
        "issue-add" => {
            need_confirm(o, "orders issue-add")?;
            let id = order_id_of(o)?;
            let kind = OrderIssueKind::parse(
                o.kind
                    .as_deref()
                    .ok_or_else(|| CliError::usage("--kind question|blocker is required"))?,
            )
            .ok_or_else(|| CliError::usage("kind must be question or blocker"))?;
            json!({"ok": true, "data": service.add_issue(&actor, &id, AddIssueRequest {
                kind,
                title: o.title.clone().ok_or_else(|| CliError::usage("--title is required"))?,
                body: o.body.clone().ok_or_else(|| CliError::usage("--body is required"))?,
                what_attempted: o.what_attempted.clone(),
                prevents_progress: o.prevents_progress.clone(),
                evidence: o.evidence.clone(),
                assistance_needed: o.assistance_needed.clone(),
                alternatives: o.alternatives.clone(),
                owner_id: o.owner_id.clone(),
            }, now)?})
        }
        "issue-update" => {
            need_confirm(o, "orders issue-update")?;
            let id = order_id_of(o)?;
            let issue_id = o
                .issue_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("issue id is required"))?;
            let expected = o
                .expected_revision
                .ok_or_else(|| CliError::usage("--expected-revision is required"))?;
            json!({"ok": true, "data": service.update_issue(&actor, &id, &issue_id, expected, UpdateIssueRequest {
                title: o.title.clone(),
                body: o.body.clone(),
                what_attempted: o.what_attempted.clone(),
                prevents_progress: o.prevents_progress.clone(),
                evidence: o.evidence.clone(),
                assistance_needed: o.assistance_needed.clone(),
                alternatives: o.alternatives.clone(),
                owner_id: o.owner_id.clone(),
                clear_owner: o.clear_owner,
            }, now)?})
        }
        "issue-status" | "issue-set-status" => {
            need_confirm(o, "orders issue-status")?;
            let id = order_id_of(o)?;
            let issue_id = o
                .issue_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("issue id is required"))?;
            let expected = o
                .expected_revision
                .ok_or_else(|| CliError::usage("--expected-revision is required"))?;
            let status = OrderIssueStatus::parse(o.state.as_deref().ok_or_else(|| {
                CliError::usage("--state <open|answered|resolved|closed> is required")
            })?)
            .ok_or_else(|| CliError::usage("unknown issue status"))?;
            json!({"ok": true, "data": service.set_issue_status(&actor, &id, &issue_id, expected, status, o.note.clone(), now)?})
        }
        "deliver-events" | "deliver" => {
            let id = order_id_of(o)?;
            json!({"ok": true, "data": service.deliver_events(&actor, &id, o.after_seq, o.limit, now)?})
        }
        "mark-delivered" => {
            let id = order_id_of(o)?;
            let seq = o
                .seq
                .or_else(|| o.positional.get(1).and_then(|value| value.parse().ok()))
                .ok_or_else(|| CliError::usage("mark-delivered requires <order> <seq> or --seq"))?;
            json!({"ok": true, "data": {"delivered_seq": service.mark_events_delivered(&actor, &id, seq, now)?}})
        }
        "delivery-status" => {
            json!({"ok": true, "data": service.event_delivery_status(&actor, &order_id_of(o)?)?})
        }
        "impact" | "impact-report" => {
            let id = order_id_of(o)?;
            let change_id = o
                .change_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("change id is required"))?;
            json!({"ok": true, "data": service.impact_report(&actor, &id, &change_id)?})
        }
        "assess-change" | "change-assess" => {
            need_confirm(o, "orders assess-change")?;
            let id = order_id_of(o)?;
            let change_id = o
                .change_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("change id is required"))?;
            json!({"ok": true, "data": service.assess_assignment_change(&actor, &id, &change_id, now)?})
        }
        "withdraw-change" | "change-withdraw" => {
            need_confirm(o, "orders withdraw-change")?;
            let id = order_id_of(o)?;
            let change_id = o
                .change_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("change id is required"))?;
            json!({"ok": true, "data": service.withdraw_assignment_change(&actor, &id, &change_id, o.note.clone(), now)?})
        }
        "adapt-tests" | "adaptation-tests" => {
            need_confirm(o, "orders adapt-tests")?;
            let id = order_id_of(o)?;
            let change_id = o
                .change_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("change id is required"))?;
            json!({"ok": true, "data": service.record_adaptation_tests(&actor, &id, &change_id, RecordAdaptationTestsRequest {
                summary: o.summary.clone().ok_or_else(|| CliError::usage("--summary is required"))?,
                test_refs: o.test_refs.clone(),
            }, now)?})
        }
        "adapt-implement" | "adaptation-implement" => {
            need_confirm(o, "orders adapt-implement")?;
            let id = order_id_of(o)?;
            let change_id = o
                .change_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("change id is required"))?;
            json!({"ok": true, "data": service.record_adaptation_implementation(&actor, &id, &change_id, RecordAdaptationImplementationRequest {
                summary: o.summary.clone().ok_or_else(|| CliError::usage("--summary is required"))?,
                artifact_paths: o.artifact_paths.clone(),
            }, now)?})
        }
        "adapt-compat" | "adaptation-compatibility" => {
            need_confirm(o, "orders adapt-compat")?;
            let id = order_id_of(o)?;
            let change_id = o
                .change_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("change id is required"))?;
            json!({"ok": true, "data": service.record_adaptation_compatibility(&actor, &id, &change_id, RecordAdaptationCompatibilityRequest {
                summary: o.summary.clone().ok_or_else(|| CliError::usage("--summary is required"))?,
                verification_refs: o.verification_refs.clone(),
            }, now)?})
        }
        "adapt-verify" | "adaptation-verify" => {
            need_confirm(o, "orders adapt-verify")?;
            let id = order_id_of(o)?;
            let change_id = o
                .change_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("change id is required"))?;
            json!({"ok": true, "data": service.record_adaptation_verification(&actor, &id, &change_id, RecordAdaptationVerificationRequest {
                summary: o.summary.clone().ok_or_else(|| CliError::usage("--summary is required"))?,
                kind: o.kind.clone().unwrap_or_default(),
                tests_passed: o.tests_passed.clone(),
                verification_refs: o.verification_refs.clone(),
            }, now)?})
        }
        "adapt-fail" | "adaptation-failure" => {
            need_confirm(o, "orders adapt-fail")?;
            let id = order_id_of(o)?;
            let change_id = o
                .change_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("change id is required"))?;
            json!({"ok": true, "data": service.record_adaptation_failure(&actor, &id, &change_id, RecordAdaptationFailureRequest {
                summary: o.summary.clone().ok_or_else(|| CliError::usage("--summary is required"))?,
                next_repair: o.next_repair.clone().ok_or_else(|| CliError::usage("--next-repair is required"))?,
                evidence_refs: o.evidence_refs.clone(),
            }, now)?})
        }
        "task-depend" | "task-dependency-add" => {
            need_confirm(o, "orders task-depend")?;
            let id = order_id_of(o)?;
            let task_id = o
                .task_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("task id is required"))?;
            let depends_on = o
                .depends_on
                .clone()
                .ok_or_else(|| CliError::usage("--depends-on <task-id> is required"))?;
            json!({"ok": true, "data": service.add_task_dependency(&actor, &id, AddTaskDependencyRequest { task_id, depends_on_task_id: depends_on }, now)?})
        }
        "task-complete" => {
            need_confirm(o, "orders task-complete")?;
            let id = order_id_of(o)?;
            let task_id = o
                .task_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("task id is required"))?;
            let expected = o
                .expected_revision
                .or(o.expected_order_revision)
                .ok_or_else(|| CliError::usage("--expected-revision is required"))?;
            json!({"ok": true, "data": service.complete_task_with_verified_result(&actor, &id, &task_id, expected, CompleteTaskRequest {
                summary: o.summary.clone().ok_or_else(|| CliError::usage("--summary is required"))?,
                verification_code: o.verification_code.clone().unwrap_or_default(),
                evidence_refs: o.evidence_refs.clone(),
                note: o.note.clone(),
            }, now)?})
        }
        "task-write" | "task-artifact-write" => {
            need_confirm(o, "orders task-write")?;
            let id = order_id_of(o)?;
            let task_id = o
                .task_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("task id is required"))?;
            let path = o
                .path
                .clone()
                .or_else(|| o.positional.get(2).cloned())
                .ok_or_else(|| CliError::usage("artifact path is required"))?;
            let content = if let Some(file) = &o.content_file {
                let metadata = std::fs::metadata(file)
                    .map_err(|_| CliError::usage("content file is unavailable"))?;
                if metadata.len() > 512 * 1024 {
                    return Err(CliError::usage(
                        "content file exceeds the 512 KiB artifact limit",
                    ));
                }
                std::fs::read_to_string(file)
                    .map_err(|_| CliError::usage("content file must be UTF-8 text"))?
            } else {
                o.content
                    .clone()
                    .ok_or_else(|| CliError::usage("--content or --content-file is required"))?
            };
            let expected = o
                .expected_revision
                .ok_or_else(|| CliError::usage("--expected-revision is required (0 creates)"))?;
            json!({"ok": true, "data": service.write_task_artifact(&actor, &id, &task_id, WriteArtifactRequest { path, content, expected_revision: expected, summary: o.summary.clone() }, now)?})
        }
        "evidence-compat" | "evidence-compatibility" => {
            need_confirm(o, "orders evidence-compat")?;
            let id = order_id_of(o)?;
            let evidence_id = o
                .evidence_id
                .clone()
                .or_else(|| o.positional.get(1).cloned())
                .ok_or_else(|| CliError::usage("evidence id is required"))?;
            let compatible = o
                .compatible
                .ok_or_else(|| CliError::usage("--compatible or --incompatible is required"))?;
            json!({"ok": true, "data": service.review_evidence_compatibility(&actor, &id, ReviewEvidenceCompatibilityRequest {
                evidence_id,
                target_assignment_revision: o.target_revision,
                compatible,
                rationale: o.rationale.clone().or(o.note.clone()).or(o.summary.clone()).ok_or_else(|| CliError::usage("--rationale is required"))?,
                change_request_id: o.change_id.clone(),
            }, now)?})
        }
        other => return Err(CliError::usage(format!("unknown orders command `{other}`"))),
    };
    Ok(result)
}
