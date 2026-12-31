//! Owner CLI for KIT.1 activity toolkits.
//!
//! The local owner CLI is the trusted administrator: it prepares tool selections for a named
//! activity and can optionally bind native developer tools to an actual project directory. Toolkit
//! selection never executes a tool, changes permissions or writes project files; mutations require
//! `--confirm`, except read-only inspection/discovery operations.

use crate::household_runtime;
use rc_core::config::config_dir;
use rc_runtime::toolkits::{
    ToolkitCatalogue, ToolkitContext, ToolkitScope, ToolkitService, ToolkitTaskOperation,
    ToolkitTaskRequest,
};
use serde_json::json;
use std::sync::Arc;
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

impl From<rc_runtime::toolkits::ToolkitError> for CliError {
    fn from(error: rc_runtime::toolkits::ToolkitError) -> Self {
        Self::failed(error.code(), error.message())
    }
}

#[derive(Default)]
struct Options {
    json: bool,
    confirm: bool,
    activity_id: Option<String>,
    activity_revision: Option<u64>,
    text: Option<String>,
    tool: Vec<String>,
    tool_id: Option<String>,
    query: Option<String>,
    include_unavailable: bool,
    limit: Option<usize>,
    max_batch: Option<usize>,
    recommendation_id: Option<String>,
    preset_name: Option<String>,
    order_id: Option<String>,
    assignment_revision: Option<u32>,
    project: Option<String>,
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
            "--include-unavailable" => options.include_unavailable = true,
            "--activity" => options.activity_id = Some(next("--activity")?),
            "--activity-revision" => {
                options.activity_revision = Some(
                    next("--activity-revision")?
                        .parse()
                        .map_err(|_| CliError::usage("--activity-revision must be an integer"))?,
                )
            }
            "--text" => options.text = Some(next("--text")?),
            "--tool" => options.tool.push(next("--tool")?),
            "--tool-id" => options.tool_id = Some(next("--tool-id")?),
            "--query" => options.query = Some(next("--query")?),
            "--limit" => {
                options.limit = Some(
                    next("--limit")?
                        .parse()
                        .map_err(|_| CliError::usage("--limit must be an integer"))?,
                )
            }
            "--max-batch" => {
                options.max_batch = Some(
                    next("--max-batch")?
                        .parse()
                        .map_err(|_| CliError::usage("--max-batch must be an integer"))?,
                )
            }
            "--recommendation" => options.recommendation_id = Some(next("--recommendation")?),
            "--preset" => options.preset_name = Some(next("--preset")?),
            "--order" => options.order_id = Some(next("--order")?),
            "--assignment-revision" => {
                options.assignment_revision = Some(
                    next("--assignment-revision")?
                        .parse()
                        .map_err(|_| CliError::usage("--assignment-revision must be an integer"))?,
                )
            }
            "--project" => options.project = Some(next("--project")?),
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
        eprintln!("toolkit: {}: {}", error.code, error.message);
    }
    error.exit
}

fn operation_from_command(command: &str) -> Option<ToolkitTaskOperation> {
    let normalized = command.replace('-', "_");
    ToolkitTaskOperation::parse(&normalized)
}

pub fn run(args: &[String]) -> Option<i32> {
    if args.first().map(String::as_str) != Some("toolkit") {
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
                "--json" | "--confirm" | "--include-unavailable"
            ) && index + 1 < rest.len()
            {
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
        Err(error) => return Some(print_error(&error, tokens.iter().any(|t| t == "--json"))),
    };
    if matches!(command.as_str(), "help" | "--help" | "-h")
        || operation_from_command(&command).is_none()
    {
        println!(
            "usage: rcommander toolkit [--json] [--confirm] <operation> [options]\n  operations: inventory | search | describe | explain | inspect | prepare | add | return | replace\n              recommend | reset | pin | unpin | use | accept-recommendation | reject-recommendation\n              switch-activity | save-preset | list-presets | apply-preset | delete-preset | metrics\n  options: --activity ID --activity-revision N --text TEXT --tool ID|FAMILY (repeatable)\n           --tool-id ID --query TEXT --include-unavailable --limit N --max-batch N\n           --recommendation ID --preset NAME --order ID --assignment-revision N --project PATH\n  mutations require --confirm; read-only inspect/search/describe/inventory/explain/list-presets/metrics do not.\n  Toolkit preparation only selects available discovery entries; it never executes tools or grants permissions."
        );
        return Some(
            if operation_from_command(&command).is_none() && command != "help" {
                2
            } else {
                0
            },
        );
    }
    let operation = operation_from_command(&command).unwrap();
    let mutating = !matches!(
        operation,
        ToolkitTaskOperation::Inventory
            | ToolkitTaskOperation::Search
            | ToolkitTaskOperation::Describe
            | ToolkitTaskOperation::Explain
            | ToolkitTaskOperation::Inspect
            | ToolkitTaskOperation::ListPresets
            | ToolkitTaskOperation::Metrics
    );
    if mutating && !options.confirm {
        let error = CliError::usage(
            "This toolkit operation mutates selection state and requires --confirm.",
        );
        return Some(print_error(&error, options.json));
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
    let mut catalogue = ToolkitCatalogue::runtime_default();
    if let Some(project) = options.project.as_deref() {
        let path = std::path::PathBuf::from(project);
        let scope = match rc_core::developer::ProjectScope::new("toolkit-cli", [&path]) {
            Ok(scope) => Arc::new(scope),
            Err(error) => {
                let error = CliError::failed("toolkit_project_invalid", &format!("{error:?}"));
                return Some(print_error(&error, options.json));
            }
        };
        catalogue = catalogue.with_developer_tools(scope, dir.join("backups"));
    }
    let service = ToolkitService::new(store, catalogue);
    let activity = options
        .activity_id
        .clone()
        .unwrap_or_else(|| "default".into());
    let scope = ToolkitScope::new(profile_id, "owner")
        .with_workspace(options.project.clone())
        .with_order(options.order_id.clone(), options.assignment_revision);
    let mut context = ToolkitContext::new(scope, activity);
    if let Some(revision) = options.activity_revision {
        context = context.with_activity_revision(revision);
    }
    let request = ToolkitTaskRequest {
        operation: Some(operation),
        activity_id: options.activity_id.clone(),
        activity_revision: options.activity_revision,
        request_text: options.text.clone(),
        tools: options.tool.clone(),
        query: options.query.clone(),
        include_unavailable: options.include_unavailable,
        limit: options.limit,
        max_batch: options.max_batch,
        recommendation_id: options.recommendation_id.clone(),
        tool_id: options.tool_id.clone(),
        preset_name: options.preset_name.clone(),
        order_id: options.order_id.clone(),
        assignment_revision: options.assignment_revision,
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    match service.execute(&context, &request, now) {
        Ok(result) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({"ok": true, "data": result}))
                    .unwrap_or_else(|_| "{}".into())
            );
            Some(0)
        }
        Err(error) => Some(print_error(&CliError::from(error), true)),
    }
}
