//! Owner CLI for KIT.2 capability routing, fallback inspection and capability workshops.
//!
//! Read-only discovery/route/resolution/list operations need no confirmation. Execution and
//! workshop/registration mutations require `--confirm`. No command downloads, installs or
//! publishes anything.

use crate::household_runtime;
use rc_core::config::config_dir;
use rc_runtime::capability_routing::RoutingAuthorization;
use rc_runtime::capability_workshop::{
    CapabilityTaskOperation, CapabilityTaskRequest, CapabilityTaskService, DistributionScope,
    WorkshopConsent, WorkshopCreateRequest,
};
use serde_json::json;
use std::time::{SystemTime, UNIX_EPOCH};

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

#[derive(Default)]
struct Options {
    json: bool,
    confirm: bool,
    capability: Option<String>,
    text: Option<String>,
    action: Option<String>,
    source: Option<String>,
    target: Option<String>,
    preferred: Option<String>,
    excluded: Vec<String>,
    max_cost: Option<u64>,
    local_only: bool,
    private: bool,
    allow_remote: bool,
    no_fallback: bool,
    order: Option<String>,
    assignment_revision: Option<u32>,
    workshop: Option<String>,
    registration: Option<String>,
    transform: Option<String>,
    behavior: Option<String>,
    environment: Option<String>,
    ownership: Option<String>,
    distribution: Option<String>,
    criteria: Vec<String>,
    verification: Vec<String>,
    accept_scope: bool,
    accepted_by: Option<String>,
    public_authorized: bool,
    reason: Option<String>,
    origin_task: Option<String>,
}

fn parse(tokens: &[String]) -> Result<Options, CliError> {
    let mut options = Options::default();
    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index].as_str();
        let mut next = |label: &str| -> Result<String, CliError> {
            index += 1;
            tokens
                .get(index)
                .cloned()
                .ok_or_else(|| CliError::usage(format!("{label} requires a value")))
        };
        match token {
            "--json" => options.json = true,
            "--confirm" => options.confirm = true,
            "--local-only" => options.local_only = true,
            "--private" => options.private = true,
            "--allow-remote" => options.allow_remote = true,
            "--no-fallback" => options.no_fallback = true,
            "--accept-scope" => options.accept_scope = true,
            "--public-authorized" => options.public_authorized = true,
            "--capability" => options.capability = Some(next("--capability")?),
            "--text" => options.text = Some(next("--text")?),
            "--action" => options.action = Some(next("--action")?),
            "--from" => options.source = Some(next("--from")?),
            "--to" => options.target = Some(next("--to")?),
            "--preferred" => options.preferred = Some(next("--preferred")?),
            "--exclude" => options.excluded.push(next("--exclude")?),
            "--max-cost" => {
                options.max_cost = Some(
                    next("--max-cost")?
                        .parse()
                        .map_err(|_| CliError::usage("--max-cost must be an integer"))?,
                )
            }
            "--order" => options.order = Some(next("--order")?),
            "--assignment-revision" => {
                options.assignment_revision = Some(
                    next("--assignment-revision")?
                        .parse()
                        .map_err(|_| CliError::usage("--assignment-revision must be an integer"))?,
                )
            }
            "--workshop" => options.workshop = Some(next("--workshop")?),
            "--registration" => options.registration = Some(next("--registration")?),
            "--transform" => options.transform = Some(next("--transform")?),
            "--behavior" => options.behavior = Some(next("--behavior")?),
            "--environment" => options.environment = Some(next("--environment")?),
            "--ownership" => options.ownership = Some(next("--ownership")?),
            "--distribution" => options.distribution = Some(next("--distribution")?),
            "--criteria" => options.criteria.push(next("--criteria")?),
            "--verification" => options.verification.push(next("--verification")?),
            "--accepted-by" => options.accepted_by = Some(next("--accepted-by")?),
            "--reason" => options.reason = Some(next("--reason")?),
            "--origin-task" => options.origin_task = Some(next("--origin-task")?),
            other => return Err(CliError::usage(format!("unknown option {other}"))),
        }
        index += 1;
    }
    Ok(options)
}

fn print_error(error: &CliError, json_output: bool) -> i32 {
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": false,
                "error": {"code": error.code, "message": error.message}
            }))
            .unwrap_or_else(|_| "{}".into())
        );
    } else {
        eprintln!("capability: {}: {}", error.code, error.message);
    }
    error.exit
}

fn operation_from_command(command: &str) -> Option<CapabilityTaskOperation> {
    let normalized = command.replace('-', "_");
    CapabilityTaskOperation::parse(&normalized).or(match normalized.as_str() {
        "providers" | "inventory" => Some(CapabilityTaskOperation::Providers),
        "route" => Some(CapabilityTaskOperation::Route),
        "execute" | "run" => Some(CapabilityTaskOperation::Execute),
        "resolve-missing" => Some(CapabilityTaskOperation::ResolveMissing),
        "workshops" => Some(CapabilityTaskOperation::WorkshopList),
        "registrations" => Some(CapabilityTaskOperation::Registrations),
        _ => None,
    })
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

pub fn run(args: &[String]) -> Option<i32> {
    if args.first().map(String::as_str) != Some("capability") {
        return None;
    }
    let rest = &args[1..];
    let mut command: Option<String> = None;
    let mut tokens: Vec<String> = Vec::new();
    let mut index = 0;
    while index < rest.len() {
        let token = &rest[index];
        if token.starts_with("--") {
            tokens.push(token.clone());
            if !matches!(
                token.as_str(),
                "--json"
                    | "--confirm"
                    | "--local-only"
                    | "--private"
                    | "--allow-remote"
                    | "--no-fallback"
                    | "--accept-scope"
                    | "--public-authorized"
            ) && index + 1 < rest.len()
            {
                index += 1;
                tokens.push(rest[index].clone());
            }
        } else if command.is_none() {
            command = Some(token.clone());
        }
        index += 1;
    }
    let command = command.unwrap_or_else(|| "help".into());
    let options = match parse(&tokens) {
        Ok(options) => options,
        Err(error) => return Some(print_error(&error, tokens.iter().any(|t| t == "--json"))),
    };
    let operation = operation_from_command(&command);
    if command == "help" || command == "--help" || command == "-h" || operation.is_none() {
        println!(
            "usage: rcommander capability [--json] [--confirm] <operation> [options]\n  operations: providers | route | execute | resolve-missing | workshop-propose | workshop-consent\n              workshop-artifact | workshop-verify | workshop-approve | workshop-reject\n              workshop-disable | workshop-remove | workshop-inspect | workshops | registrations\n  options: --capability ID --text TEXT --action NAME --from LANG --to LANG --preferred PROVIDER\n           --exclude PROVIDER --max-cost MICROS --local-only --private --allow-remote --no-fallback\n           --order ID --assignment-revision N --workshop ID --registration ID --transform NAME\n           --behavior TEXT --environment TEXT --ownership TEXT --distribution personal|project|household|public\n           --criteria TEXT --verification CODE --accept-scope --accepted-by ID --public-authorized\n           --reason TEXT --origin-task ID\n  execute and workshop/registration mutations require --confirm. Nothing is installed, downloaded or published."
        );
        return Some(if operation.is_none() && command != "help" {
            2
        } else {
            0
        });
    }
    let operation = operation.unwrap();
    let read_only = matches!(
        operation,
        CapabilityTaskOperation::Inventory
            | CapabilityTaskOperation::Providers
            | CapabilityTaskOperation::Route
            | CapabilityTaskOperation::ResolveMissing
            | CapabilityTaskOperation::WorkshopInspect
            | CapabilityTaskOperation::WorkshopList
            | CapabilityTaskOperation::Registrations
    );
    if !read_only && !options.confirm {
        return Some(print_error(
            &CliError::usage("This capability operation requires --confirm."),
            options.json,
        ));
    }
    let dir = config_dir();
    let (store, profile_id) = match household_runtime::open_host_store(&dir) {
        Ok(value) => value,
        Err(error) => {
            return Some(print_error(
                &CliError::failed(error.code(), error.message()),
                options.json,
            ));
        }
    };
    let service = CapabilityTaskService::new(
        store,
        profile_id,
        dir.join("workshops"),
        Some(dir.join("orders")),
    );
    let auth = RoutingAuthorization::owner();
    let mut request = CapabilityTaskRequest {
        operation: Some(operation),
        capability_id: options.capability.clone(),
        action: options.action.clone(),
        source_language: options.source.clone(),
        target_language: options.target.clone(),
        locality: options.local_only.then(|| "local".into()),
        allow_remote_disclosure: options.allow_remote,
        max_cost_micros: options.max_cost,
        preferred_provider_id: options.preferred.clone(),
        excluded_provider_ids: options.excluded.clone(),
        allow_fallback: !options.no_fallback,
        input_is_private: options.private,
        order_id: options.order.clone(),
        assignment_revision: options.assignment_revision,
        workshop_id: options.workshop.clone(),
        registration_id: options.registration.clone(),
        public_authorized: options.public_authorized,
        rejection_reason: options.reason.clone(),
        origin_task_id: options.origin_task.clone(),
        ..Default::default()
    };
    if matches!(
        operation,
        CapabilityTaskOperation::Route | CapabilityTaskOperation::Execute
    ) {
        let mut input = json!({"text": options.text.clone().unwrap_or_default()});
        if let Some(object) = input.as_object_mut() {
            if let Some(source) = options
                .source
                .as_deref()
                .filter(|value| !value.trim().is_empty())
            {
                object.insert("source_language".into(), json!(source));
            }
            if let Some(target) = options
                .target
                .as_deref()
                .filter(|value| !value.trim().is_empty())
            {
                object.insert("target_language".into(), json!(target));
            }
        }
        request.input = Some(input);
    }
    if operation == CapabilityTaskOperation::WorkshopPropose {
        let distribution = options
            .distribution
            .as_deref()
            .and_then(DistributionScope::parse)
            .unwrap_or(DistributionScope::Personal);
        request.workshop = Some(WorkshopCreateRequest {
            capability_id: options.capability.clone().unwrap_or_default(),
            desired_behavior: options.behavior.clone().unwrap_or_else(|| {
                "Implement the missing capability as a reviewed declarative workflow.".into()
            }),
            transform: options
                .transform
                .clone()
                .unwrap_or_else(|| "reverse_words".into()),
            input_contract: json!({
                "type": "object",
                "properties": {"text": {"type": "string", "minLength": 1, "maxLength": 4096}},
                "required": ["text"],
                "additionalProperties": false
            }),
            output_contract: json!({
                "type": "object",
                "properties": {"text": {"type": "string"}},
                "required": ["text"]
            }),
            acceptance_criteria: options.criteria.clone(),
            environment: options
                .environment
                .clone()
                .unwrap_or_else(|| "RCommander isolated profile".into()),
            required_permissions: Vec::new(),
            dependencies: Vec::new(),
            privacy_constraints: vec!["local_only".into()],
            ownership: options.ownership.clone().unwrap_or_else(|| "owner".into()),
            distribution_scope: distribution,
            verification_requirements: if options.verification.is_empty() {
                vec!["functional_acceptance".into(), "permission_review".into()]
            } else {
                options.verification.clone()
            },
            order_id: options.order.clone(),
            assignment_revision: options.assignment_revision,
            origin_task_id: options.origin_task.clone(),
        });
    }
    if operation == CapabilityTaskOperation::WorkshopConsent {
        let workshop_id = request.workshop_id.clone().unwrap_or_default();
        let scope_digest = service
            .workshop_scope_digest(&auth, &workshop_id)
            .ok()
            .flatten();
        request.consent = Some(WorkshopConsent {
            accepted: options.accept_scope,
            scope_accepted: options.accept_scope,
            accepted_by: options
                .accepted_by
                .clone()
                .unwrap_or_else(|| "owner".into()),
            accepted_at: now(),
            note: options.reason.clone(),
            scope_digest,
        });
    }
    if operation == CapabilityTaskOperation::WorkshopApprove {
        let workshop_id = request.workshop_id.clone().unwrap_or_default();
        request.scope_digest = service
            .workshop_scope_digest(&auth, &workshop_id)
            .ok()
            .flatten();
    }
    match service.execute(&auth, &request, now()) {
        Ok(result) => {
            if options.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&result).unwrap_or_else(|_| "{}".into())
                );
            } else {
                println!("ok: {}", result.operation);
                if let Some(execution) = &result.execution {
                    println!(
                        "status: {:?} provider: {}",
                        execution.status,
                        execution.provider_id.as_deref().unwrap_or("-")
                    );
                    if let Some(output) = &execution.output {
                        println!("output: {output}");
                    }
                    if let Some(code) = &execution.error_code {
                        println!("reason: {code}");
                    }
                }
                if let Some(resolution) = &result.resolution {
                    println!("status: {}", resolution.status);
                    if let Some(proposal) = &resolution.acquisition_proposal {
                        println!(
                            "offer: {} {} by {} — {} — {}",
                            proposal.application,
                            proposal.version,
                            proposal.author,
                            proposal.license,
                            proposal.project_url
                        );
                        println!("verification: {}", proposal.verification_procedure);
                        println!("rollback: {}", proposal.removal_or_rollback);
                    }
                }
                if let Some(workshop) = &result.workshop {
                    println!(
                        "workshop: {} state={} scope={}",
                        workshop.id,
                        workshop.state,
                        workshop.distribution_scope.code()
                    );
                }
                if let Some(registration) = &result.registration {
                    println!(
                        "registration: {} provider={} state={}",
                        registration.id, registration.provider_id, registration.lifecycle_state
                    );
                }
            }
            Some(0)
        }
        Err(error) => Some(print_error(
            &CliError::failed(error.code(), error.message()),
            options.json,
        )),
    }
}
