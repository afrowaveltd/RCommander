//! Headless provider/resource diagnostics shared by the desktop UI and command line.
//!
//! This deliberately reads the owner's settings and performs only bounded, read-only queries:
//! listing configured connections/models, a local discovery handshake or resource measurement.
//! It never downloads models, runs expensive inference, reads secret values or initiates paid
//! remote calls. HTTP connections on a non-loopback host require an explicit `--allow-remote`.

use crate::i18n::TranslatorStrings;
use crate::model::Model;
use rc_core::location::Location;
use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile};
use rc_core::provider_plugin::{CompatibilityVerdict, HostCompatibility, ProviderPluginCatalog};
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_runtime::provider_inspection::{ConnectionInspection, OperationInspection};
use rc_runtime::resource_coordination::{ResourceCoordinator, ResourcePolicy, ResourceSnapshot};
use serde_json::{Value, json};
use std::path::PathBuf;

const EXIT_OK: i32 = 0;
const EXIT_FAILED: i32 = 1;
const EXIT_USAGE: i32 = 2;

/// Options shared by every diagnostics command.
struct Options {
    json: bool,
    allow_remote: bool,
    generation: bool,
    connection: Option<String>,
    model: Option<String>,
}

/// Run a diagnostics subcommand. Returns `None` when `args` is not a diagnostics command.
pub fn run(args: &[String]) -> Option<i32> {
    let first = args.first()?.as_str();
    if first == "config" {
        return Some(run_config(&args[1..]));
    }
    if matches!(first, "tasks" | "waits" | "events") {
        return crate::continuation_cli::run(args);
    }
    if !matches!(first, "providers" | "models" | "resources") {
        return None;
    }
    let (json, allow_remote, generation, positional) = parse_flags(&args[1..]);
    let options = Options {
        json,
        allow_remote,
        generation,
        connection: positional.first().cloned(),
        model: None,
    };
    let result = match (
        first,
        positional.first().map(String::as_str),
        positional.get(1),
    ) {
        ("providers", Some("list"), None) => providers_list(&options),
        ("providers", Some("inspect"), Some(id)) => {
            let options = Options {
                connection: Some(id.clone()),
                ..options
            };
            providers_inspect(&options)
        }
        ("providers", Some("test"), Some(_)) => providers_probe(&options, ProbeKind::Test),
        ("providers", Some("diagnose"), Some(_)) => providers_probe(&options, ProbeKind::Diagnose),
        ("providers", Some("operations"), Some(id)) => {
            let options = Options {
                connection: Some(id.clone()),
                model: positional.get(2).cloned(),
                ..options
            };
            providers_operations(&options)
        }
        ("providers", Some("capabilities"), Some(id)) => {
            let options = Options {
                connection: Some(id.clone()),
                model: positional.get(2).cloned(),
                ..options
            };
            providers_capabilities(&options)
        }
        ("providers", Some("verify"), Some(id)) => {
            let options = Options {
                connection: Some(id.clone()),
                model: positional.get(2).cloned(),
                ..options
            };
            providers_verify(&options)
        }
        ("providers", Some("diagnosis"), Some(id)) => {
            let options = Options {
                connection: Some(id.clone()),
                model: positional.get(2).cloned(),
                ..options
            };
            providers_diagnosis(&options)
        }
        ("providers", Some("guide-tree"), None) => providers_guide_tree(&options),
        ("providers", Some("plugins"), None) => providers_plugins(&options),
        ("providers", Some("definitions"), None) => providers_definitions(&options),
        ("models", Some("list"), None) => models_list(&options),
        ("resources", Some("status"), None) => resources_status(&options),
        _ => {
            eprintln!(
                "usage: rcommander providers list|inspect <id>|test <id>|diagnose <id>|operations <id> [model]|capabilities <id> [model]|verify <id> [model] [--generation]|plugins|definitions [--json] [--allow-remote]\n\
                 \x20      rcommander models list [--json]\n\
                 \x20      rcommander resources status [--json]"
            );
            return Some(EXIT_USAGE);
        }
    };
    Some(match result {
        Ok(()) => EXIT_OK,
        Err(failure) => {
            if options.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": false,
                        "error": failure.message,
                        "code": failure.code,
                    }))
                    .unwrap_or_else(|_| "{}".into())
                );
            } else {
                eprintln!("rcommander: {}", failure.message);
            }
            failure.exit
        }
    })
}

fn parse_flags(args: &[String]) -> (bool, bool, bool, Vec<String>) {
    let mut json = false;
    let mut allow_remote = false;
    let mut generation = false;
    let mut positional = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            "--allow-remote" => allow_remote = true,
            "--generation" => generation = true,
            flag if flag.starts_with('-') => {
                eprintln!("rcommander: unknown option {flag}");
            }
            value => positional.push(value.to_string()),
        }
    }
    (json, allow_remote, generation, positional)
}

struct Failure {
    message: String,
    code: &'static str,
    exit: i32,
}

impl Failure {
    fn failed(message: impl Into<String>, code: &'static str) -> Self {
        Self {
            message: message.into(),
            code,
            exit: EXIT_FAILED,
        }
    }
}

#[derive(Clone, Copy)]
enum ProbeKind {
    Test,
    Diagnose,
}

fn load_model() -> Result<Model, Failure> {
    let path = crate::paths::settings_path();
    let history =
        rc_core::config_history::SettingsHistory::in_profile(&rc_core::config::config_dir());
    let loaded = history.load_or_recover(&path);
    match &loaded.source {
        rc_core::config_history::LoadSource::Recovered { version, .. } => eprintln!(
            "rcommander: settings.toml was invalid; restored configuration history version {version}"
        ),
        rc_core::config_history::LoadSource::Unrecoverable { problem } => {
            eprintln!("rcommander: settings.toml could not be loaded: {problem}");
        }
        _ => {}
    }
    let settings = loaded.settings;
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let strings = TranslatorStrings::discover(&crate::paths::locales_dir(), &settings.language);
    let model = Model::boot(
        settings,
        Box::new(strings),
        Location::local(&cwd),
        Location::local(&cwd),
    );
    Ok(model)
}

fn endpoint_text(connection: &ProviderConnection) -> String {
    if connection.is_native_process() {
        connection
            .executable_path()
            .unwrap_or("<engine executable not configured>")
            .to_string()
    } else {
        connection.base_url.clone()
    }
}

fn connection_json(connection: &ProviderConnection) -> Value {
    json!({
        "id": connection.id,
        "display_name": connection.label(),
        "kind": connection.kind.label(),
        "definition_id": connection.definition_id,
        "enabled": connection.enabled,
        "endpoint": endpoint_text(connection),
        "native_process": connection.is_native_process(),
        "executable": connection.executable,
        "models_dir": connection.models_dir,
        "local": connection.looks_local(),
        "requires_credential": connection.needs_credential(),
        "requires_auth": connection.requires_auth,
        "supports_streaming": connection.supports_streaming,
        "dynamic_models": connection.dynamic_models,
        "manual_models": connection.manual_model_ids(),
        "timeout_seconds": connection.timeout_seconds,
        "generation_timeout_seconds": connection.generation_timeout_seconds,
    })
}

fn model_json(model: &ModelProfile) -> Value {
    json!({
        "id": model.id,
        "model_id": model.model_id,
        "connection_id": model.connection_id,
        "enabled": model.enabled,
        "local": model.local,
        "context_tokens": model.context_tokens,
        "capabilities": model.capabilities.iter().map(|c| capability_name(*c)).collect::<Vec<_>>(),
    })
}

fn capability_name(capability: Capability) -> &'static str {
    match capability {
        Capability::Text => "text",
        Capability::Coding => "coding",
        Capability::Reasoning => "reasoning",
        Capability::Translation => "translation",
        Capability::ToolCalling => "tool_calling",
        Capability::ImageInput => "image_input",
        Capability::ImageOutput => "image_output",
        Capability::AudioInput => "audio_input",
        Capability::AudioOutput => "audio_output",
        Capability::Embeddings => "embeddings",
        Capability::StructuredOutput => "structured_output",
    }
}

fn providers_list(options: &Options) -> Result<(), Failure> {
    let model = load_model()?;
    let connections = &model.settings.agent.model_catalog.connections;
    if options.json {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &json!({"ok": true, "connections": connections.iter().map(connection_json).collect::<Vec<_>>()})
            )
            .unwrap()
        );
    } else if connections.is_empty() {
        println!("No provider connections are configured.");
    } else {
        for connection in connections {
            println!(
                "{}\t{}\t{}\t{}",
                connection.id,
                connection.kind.label(),
                endpoint_text(connection),
                if connection.enabled {
                    "enabled"
                } else {
                    "disabled"
                }
            );
        }
    }
    Ok(())
}

/// JSON view of one operation row: declaration fields stay compatible, while evidence,
/// effective availability and verification are additive fields.
fn operation_inspection_json(row: &OperationInspection) -> Value {
    let mut value = serde_json::to_value(&row.resolution).unwrap_or_else(|_| json!({}));
    value["verified"] = json!(row.verified);
    value["declaration_verified"] = json!(row.resolution.verified);
    value["adapter_implementation"] = json!(row.adapter_implementation.code());
    value["effective_availability"] =
        serde_json::to_value(&row.effective_availability).unwrap_or(Value::Null);
    value["verification"] = json!(row.verification.code());
    value["model_specific"] = json!(row.model_specific);
    value["evidence"] = serde_json::to_value(&row.evidence).unwrap_or(Value::Null);
    value["stale_evidence"] = serde_json::to_value(&row.stale_evidence).unwrap_or(Value::Null);
    value["authorization_required"] = json!(row.authorization_required);
    value["model_declared_support"] = json!(row.model_declared_support);
    value["next_step"] = json!(row.next_step.code());
    value
}

fn inspection_json(report: &ConnectionInspection) -> Value {
    let operations: Vec<Value> = report
        .operations
        .iter()
        .map(operation_inspection_json)
        .collect();
    json!({
        "ok": true,
        "passive": report.passive,
        "connection": report.connection_id,
        "display_name": report.display_name,
        "kind": report.kind.label(),
        "protocol": report.protocol,
        "adapter_id": report.adapter_id,
        "adapter_version": report.adapter_version,
        "protocol_version": report.protocol_version,
        "definition_id": report.definition_id,
        "definition": report.definition_id.clone().unwrap_or_default(),
        "definition_state": serde_json::to_value(&report.definition.state).unwrap_or(Value::Null),
        "definition_detail": serde_json::to_value(&report.definition).unwrap_or(Value::Null),
        "extensions": serde_json::to_value(&report.extensions).unwrap_or(Value::Null),
        "models": serde_json::to_value(&report.models).unwrap_or(Value::Null),
        "selected_model": report.selected_model,
        "selected_provider_model": report.selected_provider_model,
        "credential": report.credential.code(),
        "health": serde_json::to_value(&report.health).unwrap_or(Value::Null),
        "evidence_store_problem": report.evidence_store_problem,
        "catalogue_version": rc_core::provider_operations::CATALOGUE_VERSION,
        "operations": operations,
    })
}

fn print_inspection_text(report: &ConnectionInspection) {
    println!(
        "{} ({}) — adapter {} [{}]",
        report.connection_id, report.display_name, report.adapter_id, report.protocol_version
    );
    println!(
        "  provider definition: {} ({})",
        report.definition_id.as_deref().unwrap_or("manual"),
        report.definition.state.code()
    );
    for extension in &report.extensions {
        println!(
            "  extension: {} [{}]",
            extension.source_id,
            extension.state.code()
        );
    }
    if let Some(health) = &report.health {
        println!(
            "  last reachability: {} ({}{})",
            if health.reachable {
                "reachable"
            } else {
                "unreachable"
            },
            health.explanation,
            if health.fresh { "" } else { ", stale" }
        );
    }
    if let Some(problem) = &report.evidence_store_problem {
        println!("  evidence store: {problem}");
    }
    for row in &report.operations {
        if matches!(
            row.effective_availability,
            rc_core::provider_operations::Availability::Unknown
        ) && row.resolution.supplier.is_none()
            && row.evidence.is_none()
            && row.stale_evidence.is_none()
        {
            continue;
        }
        let supplier = row
            .resolution
            .supplier
            .as_ref()
            .map(|supplier| supplier.source_id.as_str())
            .unwrap_or("-");
        let effective = row
            .effective_availability
            .detail()
            .map(|detail| format!(" ({detail})"))
            .unwrap_or_default();
        println!(
            "{}\t{}{}\tsupplier={}\tprovenance={}\tverification={}\tverified={}",
            row.operation.as_str(),
            row.effective_availability.code(),
            effective,
            supplier,
            row.resolution.provenance.code(),
            row.verification.code(),
            row.verified
        );
        if let Some(evidence) = &row.evidence {
            println!(
                "  evidence: {} at {} from {} [{}]",
                evidence.status.code(),
                evidence.observed_at,
                evidence.adapter_id,
                evidence.environment.code()
            );
        }
        if let Some(evidence) = &row.stale_evidence {
            println!(
                "  earlier evidence (stale): {} at {} — {}",
                evidence.status.code(),
                evidence.observed_at,
                evidence.stale_reason.as_deref().unwrap_or("not current")
            );
        }
    }
}

fn providers_operations(options: &Options) -> Result<(), Failure> {
    let model = load_model()?;
    let id = options
        .connection
        .as_deref()
        .ok_or_else(|| Failure::failed("providers operations needs a connection id", "usage"))?;
    let report = model
        .provider_capability_inspection(id, options.model.as_deref())
        .map_err(|error| Failure::failed(error, "provider.inspection"))?;
    if options.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&inspection_json(&report)).unwrap()
        );
    } else {
        print_inspection_text(&report);
    }
    Ok(())
}

/// Passive staged diagnosis plus typed repair proposals for one connection (headless service
/// shared with the Setup Guide and future authorized agents). Never contacts a provider.
fn providers_diagnosis(options: &Options) -> Result<(), Failure> {
    let model = load_model()?;
    let id = options
        .connection
        .as_deref()
        .ok_or_else(|| Failure::failed("providers diagnosis needs a connection id", "usage"))?;
    let (diagnosis, repairs) = model
        .provider_repairs(id, options.model.as_deref())
        .map_err(|reason| Failure::failed(reason, "diagnosis_failed"))?;
    let value = json!({
        "ok": true,
        "passive": true,
        "connection": diagnosis.connection_id,
        "display_name": diagnosis.display_name,
        "kind": diagnosis.kind,
        "definition_id": diagnosis.definition_id,
        "summary_key": diagnosis.summary_key,
        "summary_detail": diagnosis.summary_detail,
        "first_blocker": diagnosis.first_blocker,
        "independent_issues": diagnosis.independent_issues,
        "next_action": diagnosis.next_action.code(),
        "stages": diagnosis.stages.iter().map(|stage| json!({
            "id": stage.id,
            "title_key": stage.title_key,
            "status": stage.status.code(),
            "detail_key": stage.detail_key,
            "detail": stage.detail,
        })).collect::<Vec<_>>(),
        "facts": {
            "architectural_context": diagnosis.facts.architectural_context,
            "configured_context": diagnosis.facts.configured_context,
            "active_context": diagnosis.facts.active_context,
            "context_available": diagnosis.facts.context_available,
            "answer_reserve": diagnosis.facts.answer_reserve,
            "price_known": diagnosis.facts.price_known,
            "ram_available_bytes": diagnosis.facts.ram_available_bytes,
            "vram_available_bytes": diagnosis.facts.vram_available_bytes,
        },
        "repairs": repairs.iter().map(|repair| json!({
            "id": repair.id,
            "kind": repair.kind.code(),
            "title_key": repair.kind.title_key(),
            "connection_id": repair.connection_id,
            "model_id": repair.model_id,
            "problem_key": repair.problem_key,
            "proposed_summary": repair.proposed_summary(),
            "evidence": repair.evidence,
            "assumptions": repair.assumptions,
            "affected_settings": repair.affected_settings,
            "expected_outcome_key": repair.expected_outcome_key,
            "required_permission": repair.required_permission.code(),
            "reversible": repair.reversible,
            "verify_step": repair.verify_step,
            "baseline_revision": repair.baseline_revision,
            "stale": repair.is_stale(&model.settings),
        })).collect::<Vec<_>>(),
    });
    if options.json {
        println!("{}", serde_json::to_string_pretty(&value).unwrap());
    } else {
        println!(
            "Connection: {} ({})",
            diagnosis.connection_id, diagnosis.display_name
        );
        println!("  summary: {}", diagnosis.summary_key);
        for stage in &diagnosis.stages {
            println!(
                "  {} [{}] {}",
                stage.id,
                stage.status.code(),
                stage.detail_key.as_deref().unwrap_or("")
            );
        }
        if repair_list_is_empty(&repairs) {
            println!("  repairs: none proposed");
        } else {
            for repair in &repairs {
                println!(
                    "  repair {} ({}) -> {} [{}]",
                    repair.id,
                    repair.kind.code(),
                    repair.proposed_summary(),
                    repair.required_permission.code()
                );
            }
        }
    }
    Ok(())
}

fn repair_list_is_empty<T>(items: &[T]) -> bool {
    items.is_empty()
}

/// Dynamic Setup Guide tree as a headless plan for authorized agents (passive; no execution).
fn providers_guide_tree(options: &Options) -> Result<(), Failure> {
    let model = load_model()?;
    let tree = model.provider_guide_tree();
    let value = json!({
        "ok": true,
        "passive": true,
        "chapters": tree.chapters.iter().map(|chapter| json!({
            "id": chapter.id,
            "parent": chapter.parent,
            "title": chapter.title,
            "title_key": chapter.title_key,
            "level": match chapter.level {
                rc_runtime::configuration::ConfigLevel::Simple => "simple",
                rc_runtime::configuration::ConfigLevel::Advanced => "advanced",
                rc_runtime::configuration::ConfigLevel::Full => "full",
            },
            "order": chapter.order,
            "source": chapter.source.code(),
            "step_id": chapter.step_id,
            "connection_id": chapter.connection_id,
            "definition_id": chapter.definition_id,
            "plugin_id": chapter.plugin_id,
            "status": chapter.status.code(),
            "status_key": chapter.status_key,
            "next_action": chapter.next_action.code(),
            "declarative": chapter.declarative,
            "operations": chapter.operations,
        })).collect::<Vec<_>>(),
        "problems": tree.problems,
    });
    if options.json {
        println!("{}", serde_json::to_string_pretty(&value).unwrap());
    } else {
        for chapter in &tree.chapters {
            let margin = if chapter.parent.is_some() { "  " } else { "" };
            println!(
                "{margin}{} [{}] {} ({})",
                chapter.id,
                chapter.status.code(),
                chapter
                    .title_key
                    .as_deref()
                    .unwrap_or(chapter.title.as_str()),
                chapter.source.code()
            );
        }
    }
    Ok(())
}

fn providers_capabilities(options: &Options) -> Result<(), Failure> {
    let model = load_model()?;
    let id = options
        .connection
        .as_deref()
        .ok_or_else(|| Failure::failed("providers capabilities needs a connection id", "usage"))?;
    let report = model
        .provider_capability_inspection(id, options.model.as_deref())
        .map_err(|error| Failure::failed(error, "provider.inspection"))?;
    if options.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&inspection_json(&report)).unwrap()
        );
    } else {
        print_inspection_text(&report);
    }
    Ok(())
}

/// Opt-in active verification harness. Metadata-only by default; generation requires the
/// explicit `--generation` flag, uses a tiny bounded request through the quota ledger and never
/// runs automatically from passive inspection or the view.
fn providers_verify(options: &Options) -> Result<(), Failure> {
    let mut model = load_model()?;
    let id = options
        .connection
        .as_deref()
        .ok_or_else(|| Failure::failed("providers verify needs a connection id", "usage"))?;
    let connection = find_connection(&model, id)?;
    if is_remote(connection) && !options.allow_remote && !model.settings.agent.allow_remote_models {
        return Err(Failure::failed(
            "the configured endpoint is remote; pass --allow-remote for this explicit verification",
            "provider.remote_not_allowed",
        ));
    }
    let scope = if options.generation {
        rc_runtime::provider_verification::VerificationScope::bounded_generation(true)
    } else {
        rc_runtime::provider_verification::VerificationScope::metadata_only()
    };
    let report = model
        .verify_provider_capabilities(id, options.model.as_deref(), scope, options.allow_remote)
        .map_err(|error| Failure::failed(error, "provider.verification"))?;
    let ok = report.steps.iter().all(|step| step.ok);
    if options.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": ok,
                "metadata_only": report.metadata_only,
                "connection": report.connection_id,
                "model": report.model_id,
                "scope": report.scope,
                "evidence_recorded": report.evidence_recorded,
                "steps": report.steps,
            }))
            .unwrap()
        );
    } else {
        println!(
            "{} verification for {} ({})",
            if report.metadata_only {
                "Metadata-only"
            } else {
                "Bounded"
            },
            report.connection_id,
            report.model_id.as_deref().unwrap_or("no model")
        );
        for step in &report.steps {
            println!(
                "  {}: {} — {}",
                step.step,
                if step.ok { "ok" } else { "failed" },
                step.detail
            );
        }
    }
    Ok(())
}

/// List bundled presets and owner-installed declarative provider definitions.
///
/// Reads small JSON files only: never executes a definition and never contacts a provider.
fn providers_definitions(options: &Options) -> Result<(), Failure> {
    let model = load_model()?;
    let catalog = model.provider_definitions();
    if options.json {
        let definitions: Vec<Value> = catalog
            .definitions
            .iter()
            .map(|loaded| {
                let definition = &loaded.definition;
                let integration = rc_core::provider_definition::integration(definition);
                let enabled = model.settings.plugins.is_enabled(
                    &rc_core::provider_definition::definition_plugin_id(&definition.id),
                );
                json!({
                    "id": definition.id,
                    "display_name": definition.display_name,
                    "description": definition.description,
                    "engine": definition.engine.as_str(),
                    "base_url": definition.base_url,
                    "requires_auth": definition.requires_auth,
                    "supports_streaming": definition.supports_streaming,
                    "dynamic_models": definition.dynamic_models,
                    "timeout_seconds": definition.timeout_seconds,
                    "models": definition.models.iter().map(|model| model.name.clone()).collect::<Vec<_>>(),
                    "docs_url": definition.docs_url,
                    "bundled": loaded.bundled,
                    "path": loaded.path.to_string_lossy(),
                    "owner_enabled": enabled,
                    "integration": integration.as_str(),
                    "usable": integration.is_usable() && enabled,
                })
            })
            .collect();
        let problems: Vec<Value> = catalog
            .problems
            .iter()
            .map(|problem| {
                json!({
                    "file": problem.file,
                    "path": problem.path.to_string_lossy(),
                    "reason": problem.reason,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "definitions": definitions,
                "problems": problems,
            }))
            .unwrap()
        );
    } else {
        if catalog.definitions.is_empty() {
            println!("No provider definitions are installed.");
        }
        for loaded in &catalog.definitions {
            let definition = &loaded.definition;
            let integration = rc_core::provider_definition::integration(definition);
            let enabled = model.settings.plugins.is_enabled(
                &rc_core::provider_definition::definition_plugin_id(&definition.id),
            );
            println!(
                "{}\t{}\t{}\t{}\t{}",
                definition.id,
                definition.engine.as_str(),
                definition.base_url,
                integration.as_str(),
                if enabled { "enabled" } else { "disabled" }
            );
        }
        for problem in &catalog.problems {
            eprintln!("{}: {}", problem.file, problem.reason);
        }
    }
    Ok(())
}

fn providers_plugins(options: &Options) -> Result<(), Failure> {
    let model = load_model()?;
    let host = HostCompatibility::new(crate::VERSION);
    let catalog = ProviderPluginCatalog::discover_in(&model.plugin_dir());
    let rows: Vec<Value> = catalog
        .plugins
        .iter()
        .map(|plugin| {
            let verdict = plugin.compatibility_against(&host);
            json!({
                "id": plugin.id,
                "source_id": plugin.source_id(),
                "name": plugin.name,
                "version": plugin.version,
                "kind": plugin.kind.code(),
                "definition_id": plugin.definition.id,
                "protocol": plugin.definition.protocol.as_str(),
                "endpoint": plugin.definition.base_url,
                "loopback": plugin.definition.is_loopback(),
                "enabled": model.settings.plugins.is_enabled(&plugin.id),
                "compatible": verdict.is_compatible(),
                "compatibility_detail": match &verdict {
                    CompatibilityVerdict::Compatible => Value::Null,
                    CompatibilityVerdict::Incompatible(reason) => json!(reason),
                },
                "operations": plugin.operations.iter().map(|entry| entry.operation.as_str()).collect::<Vec<_>>(),
                "credits": plugin.credits.iter().map(|credit| json!({
                    "name": credit.name,
                    "author": credit.author,
                    "url": credit.url,
                    "license": credit.license,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    let problems: Vec<Value> = catalog
        .problems
        .iter()
        .map(
            |problem| json!({"path": problem.path.display().to_string(), "reason": problem.reason}),
        )
        .collect();
    if options.json {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &json!({"ok": true, "plugins": rows, "problems": problems})
            )
            .unwrap()
        );
    } else {
        if rows.is_empty() {
            println!(
                "No provider plugins installed in {}.",
                model.plugin_dir().display()
            );
        }
        for plugin in &catalog.plugins {
            let verdict = plugin.compatibility_against(&host);
            println!(
                "{}\tv{}\t{}\tdefinition={}\tprotocol={}\t{}\t{}",
                plugin.source_id(),
                plugin.version,
                plugin.kind.code(),
                plugin.definition.id,
                plugin.definition.protocol.as_str(),
                if model.settings.plugins.is_enabled(&plugin.id) {
                    "enabled"
                } else {
                    "disabled"
                },
                match verdict {
                    CompatibilityVerdict::Compatible => "compatible".to_string(),
                    CompatibilityVerdict::Incompatible(reason) => format!("INCOMPATIBLE: {reason}"),
                }
            );
        }
        for problem in &catalog.problems {
            println!("problem in {}: {}", problem.path.display(), problem.reason);
        }
    }
    Ok(())
}

fn find_connection<'a>(model: &'a Model, id: &str) -> Result<&'a ProviderConnection, Failure> {
    model
        .settings
        .agent
        .model_catalog
        .connections
        .iter()
        .find(|connection| connection.id == id)
        .ok_or_else(|| {
            Failure::failed(
                format!("no provider connection named '{id}'"),
                "provider.unknown",
            )
        })
}

fn providers_inspect(options: &Options) -> Result<(), Failure> {
    let model = load_model()?;
    let id = options
        .connection
        .as_deref()
        .ok_or_else(|| Failure::failed("providers inspect needs a connection id", "usage"))?;
    let connection = find_connection(&model, id)?;
    let models: Vec<_> = model
        .settings
        .agent
        .model_catalog
        .models
        .iter()
        .filter(|entry| entry.connection_id == connection.id)
        .map(model_json)
        .collect();
    let validation_error = connection.validate().err().map(|error| error.to_string());
    let value = json!({
        "ok": true,
        "connection": connection_json(connection),
        "models": models,
        "validation_error": validation_error,
        "capabilities": {
            "model_discovery": connection.kind.model_management().discover,
            "install": connection.kind.model_management().install,
            "remove": connection.kind.model_management().remove,
            "serves_local_inference": connection.kind.serves_local_inference(),
            "native_tool_calling": connection.kind != ProviderKind::LocalMaxxer,
        },
    });
    if options.json {
        println!("{}", serde_json::to_string_pretty(&value).unwrap());
    } else {
        println!("Connection: {}", connection.id);
        println!("  kind: {}", connection.kind.label());
        println!("  endpoint: {}", endpoint_text(connection));
        println!("  local: {}", connection.looks_local());
        println!("  enabled: {}", connection.enabled);
        println!("  models: {}", models.len());
        if let Some(error) = validation_error {
            println!("  validation: {error}");
        }
    }
    Ok(())
}

fn is_remote(connection: &ProviderConnection) -> bool {
    !connection.looks_local() && !connection.is_native_process()
}

fn providers_probe(options: &Options, probe: ProbeKind) -> Result<(), Failure> {
    let model = load_model()?;
    let id = options
        .connection
        .as_deref()
        .ok_or_else(|| Failure::failed("this command needs a connection id", "usage"))?;
    let connection = find_connection(&model, id)?;
    connection
        .validate()
        .map_err(|error| Failure::failed(error.to_string(), "provider.invalid"))?;
    if is_remote(connection) && !options.allow_remote {
        return Err(Failure::failed(
            "the configured endpoint is remote; pass --allow-remote to make a read-only model-listing request",
            "provider.remote_not_allowed",
        ));
    }
    let provider = model
        .provider_for_connection(connection)
        .map_err(|error| Failure::failed(error, "provider.unavailable"))?;
    let now = chrono::Local::now().timestamp();
    let listed = match provider.list_models() {
        Ok(listed) => {
            let observed = provider.last_model_listing();
            let _ = model.record_listing_outcome(
                &model.settings.agent.model_catalog,
                connection,
                observed,
                &listed,
                now,
            );
            model.record_connection_reachable(
                connection,
                "a diagnostics probe listed models",
                rc_core::provider_evidence::EvidenceSource::ProviderListing,
                now,
            );
            listed
        }
        Err(error) => {
            model.record_provider_error_health(
                connection,
                &error,
                rc_core::provider_evidence::EvidenceSource::ProviderListing,
                now,
            );
            return Err(Failure::failed(error.to_string(), "provider.unreachable"));
        }
    };
    let loaded: Vec<_> = listed
        .iter()
        .filter_map(|entry| {
            provider
                .model_loaded(&entry.id)
                .ok()
                .flatten()
                .map(|loaded| (entry.id.clone(), loaded))
        })
        .collect();
    let details = match probe {
        ProbeKind::Diagnose => {
            let mut rows = Vec::new();
            for entry in &listed {
                let context = provider.model_context_tokens(&entry.id).ok().flatten();
                rows.push(json!({
                    "id": entry.id,
                    "size": entry.size,
                    "context_tokens": entry.context_tokens.map(|tokens| tokens.get()).or(context),
                    "loaded": provider.model_loaded(&entry.id).ok().flatten(),
                }));
            }
            rows
        }
        ProbeKind::Test => Vec::new(),
    };
    let report = json!({
        "ok": true,
        "connection": connection.id,
        "kind": connection.kind.label(),
        "endpoint": endpoint_text(connection),
        "reachable": true,
        "models": listed.iter().map(|entry| entry.id.clone()).collect::<Vec<_>>(),
        "loaded": loaded,
        "detailed": details,
    });
    if options.json {
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
    } else {
        println!(
            "{} is reachable at {} ({} model(s))",
            connection.id,
            endpoint_text(connection),
            listed.len()
        );
        for entry in &listed {
            println!(
                "  {}  size={:?}  context={:?}  loaded={:?}",
                entry.id,
                entry.size,
                entry.context_tokens,
                provider.model_loaded(&entry.id).ok().flatten()
            );
        }
        if connection.kind == ProviderKind::LocalMaxxer {
            println!("  note: native IPC provider; text generation only, no native tool calling");
        }
    }
    Ok(())
}

fn models_list(options: &Options) -> Result<(), Failure> {
    let model = load_model()?;
    let catalog: &ModelCatalog = &model.settings.agent.model_catalog;
    if options.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "models": catalog.models.iter().map(model_json).collect::<Vec<_>>(),
                "routes": catalog.routes.iter().map(|route| json!({
                    "task": route.task,
                    "model_ids": route.model_ids,
                })).collect::<Vec<_>>(),
            }))
            .unwrap()
        );
    } else if catalog.models.is_empty() {
        println!("No models are configured.");
    } else {
        for entry in &catalog.models {
            println!(
                "{}\t{}\t{}\t{}",
                entry.id,
                entry.connection_id,
                entry.model_id,
                if entry.enabled { "enabled" } else { "disabled" }
            );
        }
    }
    Ok(())
}

fn resources_status(options: &Options) -> Result<(), Failure> {
    let coordinator = ResourceCoordinator::new(ResourcePolicy::Wait);
    let snapshot = ResourceSnapshot::measure();
    let overview = coordinator.overview(&snapshot);
    if options.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "logical_cpus": overview.logical_cpus,
                "ram_total_bytes": overview.ram_total_bytes,
                "ram_available_bytes": overview.ram_available_bytes,
                "ram_reserved_by_rcommander_bytes": overview.ram_reserved_by_rcommander_bytes,
                "vram_total_bytes": overview.vram_total_bytes,
                "vram_available_bytes": overview.vram_available_bytes,
                "vram_reserved_by_rcommander_bytes": overview.vram_reserved_by_rcommander_bytes,
                "gpu_name": overview.gpu_name,
                "external_gpu_attribution_available": overview.external_gpu_attribution_available,
                "active_reservations": overview.active_reservations,
                "reservation_scope": "process_local",
                "cross_process_reservations_visible": false,
                "scope_note": "This fresh CLI process cannot see reservations or coordination owned by another application process; GPU usage outside RCommander is shown only as aggregate telemetry when available.",
                "ram_source": snapshot.ram_source.code(),
                "vram_source": snapshot.vram_source.code(),
                "vram_detail": snapshot.vram_source.detail(),
            }))
            .unwrap()
        );
    } else {
        println!("RCommander resource overview");
        println!("  logical CPUs: {:?}", overview.logical_cpus);
        println!(
            "  RAM: {:?} available / {:?} total (reserved by RCommander: {} bytes)",
            overview.ram_available_bytes,
            overview.ram_total_bytes,
            overview.ram_reserved_by_rcommander_bytes
        );
        match (overview.vram_available_bytes, overview.vram_total_bytes) {
            (Some(available), Some(total)) => println!(
                "  VRAM: {available} available / {total} total (reserved: {} bytes, aggregate external usage)",
                overview.vram_reserved_by_rcommander_bytes
            ),
            _ => println!(
                "  VRAM: unknown ({})",
                snapshot
                    .vram_source
                    .detail()
                    .unwrap_or("no GPU telemetry API available")
            ),
        }
        println!("  active reservations: {}", overview.active_reservations);
        println!(
            "  reservation scope: process-local to this CLI invocation; other processes' reservations are not visible (external GPU usage is aggregate telemetry only)"
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Typed configuration contract CLI (POL.0c.2) — same registry as Guide/Settings
// ---------------------------------------------------------------------------

fn run_config(args: &[String]) -> i32 {
    let mut json = false;
    let mut level = rc_runtime::configuration::ConfigLevel::Simple;
    let mut target: Option<String> = None;
    let mut rollback_keys: Option<Vec<String>> = None;
    let mut positional = Vec::new();
    for arg in args {
        if arg == "--json" {
            json = true;
        } else if let Some(value) = arg.strip_prefix("--keys=") {
            rollback_keys = Some(
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|key| !key.is_empty())
                    .map(str::to_string)
                    .collect(),
            );
        } else if let Some(value) = arg.strip_prefix("--level=") {
            level = match value {
                "advanced" => rc_runtime::configuration::ConfigLevel::Advanced,
                "full" => rc_runtime::configuration::ConfigLevel::Full,
                _ => rc_runtime::configuration::ConfigLevel::Simple,
            };
        } else if let Some(value) = arg.strip_prefix("--target=") {
            target = Some(value.to_string());
        } else if arg.starts_with('-') {
            eprintln!("rcommander config: unknown option {arg}");
            return EXIT_USAGE;
        } else {
            positional.push(arg.clone());
        }
    }
    let model = match load_model() {
        Ok(model) => model,
        Err(failure) => {
            eprintln!("rcommander config: {}", failure.message);
            return failure.exit;
        }
    };
    let step = positional.get(1).map(String::as_str);
    let value_text = positional.get(2).map(String::as_str);
    let settings_path = crate::paths::settings_path();
    let config_history =
        rc_core::config_history::SettingsHistory::in_profile(&rc_core::config::config_dir());
    let baseline_digest = rc_core::config_history::file_digest(&settings_path);
    let result = match positional.first().map(String::as_str) {
        Some("history") => {
            let entries = config_history.entries();
            let rows: Vec<Value> = entries
                .iter()
                .map(|entry| {
                    json!({
                        "version": entry.version,
                        "created_unix": entry.created_unix,
                        "origin": entry.origin,
                        "digest": entry.digest,
                        "bytes": entry.bytes,
                        "verified": config_history.verify_entry(entry),
                    })
                })
                .collect();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"ok": true, "entries": rows})).unwrap()
                );
            } else if entries.is_empty() {
                println!("No configuration history yet.");
            } else {
                for entry in &entries {
                    println!(
                        "v{}\t{}\torigin={}\t{} bytes\t{}",
                        entry.version,
                        entry.created_unix,
                        entry.origin,
                        entry.bytes,
                        if config_history.verify_entry(entry) {
                            "verified"
                        } else {
                            "DAMAGED"
                        }
                    );
                }
            }
            Ok(())
        }
        Some("inspect-history") => {
            let Some(version) = step.and_then(|text| text.parse::<u32>().ok()) else {
                return EXIT_USAGE;
            };
            match config_history.load_version(version) {
                Ok((restored, entry)) => {
                    let changed = rc_core::config_history::diff_keys(&restored, &model.settings);
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "ok": true,
                                "entry": entry,
                                "changed_keys": changed,
                            }))
                            .unwrap()
                        );
                    } else {
                        println!(
                            "History version {} (superseded by {}) differs from current settings in {} key(s):",
                            entry.version,
                            entry.origin,
                            changed.len()
                        );
                        for key in &changed {
                            println!("  {key}");
                        }
                    }
                    Ok(())
                }
                Err(error) => Err(Failure::failed(error.to_string(), "config.history")),
            }
        }
        Some("rollback") => {
            let Some(version) = step.and_then(|text| text.parse::<u32>().ok()) else {
                return EXIT_USAGE;
            };
            let now = rc_core::config_history::unix_now();
            let outcome = if let Some(keys) = &rollback_keys {
                config_history.restore_keys(&settings_path, version, keys, "cli", now)
            } else {
                config_history.restore_version(&settings_path, version, "cli", now)
            };
            match outcome {
                Ok(receipt) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "ok": true,
                                "restored_version": version,
                                "backup_version": receipt.backup_version,
                                "digest": receipt.digest,
                            }))
                            .unwrap()
                        );
                    } else {
                        println!(
                            "Restored version {version} ({})",
                            rollback_keys
                                .as_ref()
                                .map(|keys| format!("keys: {}", keys.join(", ")))
                                .unwrap_or_else(|| "full configuration".to_string())
                        );
                    }
                    Ok(())
                }
                Err(error) => Err(Failure::failed(error.to_string(), "config.history")),
            }
        }
        Some("list") => {
            if json {
                let categories: Vec<Value> = rc_runtime::configuration::categories()
                    .iter()
                    .map(|category| {
                        let steps: Vec<Value> =
                            rc_runtime::configuration::steps_for_category(category.id, level)
                                .into_iter()
                                .map(|step| {
                                    json!({
                                        "id": step.id,
                                        "title_key": step.title_key,
                                        "help_key": step.help_key,
                                        "level": format!("{:?}", step.level).to_lowercase(),
                                        "owner": step.owner,
                                        "manual_only": step.manual_only,
                                        "agent_access": step.agent_access,
                                        "destination": step.destination.code(),
                                        "goal_aliases": step.goal_aliases,
                                        "prerequisites": step.prerequisites,
                                        "dependents": step.dependents,
                                    })
                                })
                                .collect();
                        json!({
                            "id": category.id,
                            "title_key": category.title_key,
                            "description_key": category.description_key,
                            "steps": steps,
                        })
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"ok": true, "categories": categories}))
                        .unwrap()
                );
            } else {
                for category in rc_runtime::configuration::categories() {
                    println!("{} ({})", category.id, category.title_key);
                    for step in rc_runtime::configuration::steps_for_category(category.id, level) {
                        println!(
                            "  {}\t{}\t{}\t{}",
                            step.id,
                            step.title_key,
                            step.destination.code(),
                            if step.manual_only {
                                "manual"
                            } else if step.agent_access {
                                "typed+agent"
                            } else {
                                "typed"
                            }
                        );
                    }
                }
            }
            Ok(())
        }
        Some("search") => {
            let query = positional.get(1).map(String::as_str).unwrap_or("");
            let found = rc_runtime::configuration::search(query, level);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "query": query,
                        "steps": found.iter().map(|step| json!({
                            "id": step.id, "title_key": step.title_key,
                            "destination": step.destination.code(),
                            "goal_aliases": step.goal_aliases,
                        })).collect::<Vec<_>>()
                    }))
                    .unwrap()
                );
            } else if found.is_empty() {
                println!("No configuration step matches {query:?}.");
            } else {
                for step in found {
                    println!(
                        "{}\t{}\t{}",
                        step.id,
                        step.title_key,
                        step.destination.code()
                    );
                }
            }
            Ok(())
        }
        Some("inspect") => {
            let Some(step) = step else {
                return EXIT_USAGE;
            };
            match rc_runtime::configuration::inspect(&model.settings, step, target.as_deref(), &[])
            {
                Ok(state) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({"ok": true, "state": state}))
                                .unwrap()
                        );
                    } else {
                        println!("{}: {}", state.step_id, state.status.key());
                        println!("  current: {:?}", state.current);
                        println!("  effective: {:?}", state.effective);
                        for line in state.evidence {
                            println!("  - {line}");
                        }
                    }
                    Ok(())
                }
                Err(error) => Err(Failure::failed(error.to_string(), "config.invalid")),
            }
        }
        Some("diagnose") => {
            let Some(step) = step else {
                return EXIT_USAGE;
            };
            let diagnosis =
                rc_runtime::configuration::diagnose(&model.settings, step, target.as_deref());
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"ok": true, "diagnosis": diagnosis}))
                        .unwrap()
                );
            } else {
                println!("{}: {}", diagnosis.step_id, diagnosis.status.key());
                for finding in &diagnosis.findings {
                    println!("  - {finding}");
                }
            }
            Ok(())
        }
        Some("preview") | Some("apply") => {
            let (Some(step), Some(text)) = (step, value_text) else {
                return EXIT_USAGE;
            };
            let value: rc_runtime::configuration::ConfigValue = match serde_json::from_str(text) {
                Ok(value) => value,
                Err(error) => {
                    eprintln!("rcommander config: value must be a JSON ConfigValue: {error}");
                    return EXIT_USAGE;
                }
            };
            let patch = rc_runtime::configuration::ConfigPatch {
                step_id: step.to_string(),
                target: target.clone(),
                value,
            };
            let revision = rc_runtime::configuration::revision(&model.settings);
            match rc_runtime::configuration::propose(&model.settings, patch, revision) {
                Ok(proposal) => {
                    if positional.first().map(String::as_str) == Some("preview") {
                        if json {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(
                                    &json!({"ok": true, "proposal": proposal})
                                )
                                .unwrap()
                            );
                        } else {
                            println!(
                                "Proposal {} ({} change(s))",
                                proposal.id,
                                proposal.changes.len()
                            );
                            for change in &proposal.changes {
                                println!(
                                    "  {}: {:?} -> {:?}",
                                    change.step_id, change.before, change.after
                                );
                            }
                            for warning in &proposal.warnings {
                                println!("  warning: {} — {}", warning.code, warning.detail);
                            }
                        }
                        Ok(())
                    } else {
                        let mut settings = model.settings.clone();
                        match rc_runtime::configuration::apply(&mut settings, &proposal) {
                            Ok(receipt) => {
                                let path = &settings_path;
                                if let Err(error) = config_history.save(
                                    path,
                                    &settings,
                                    &format!(
                                        "cli.config.apply:{}",
                                        positional.get(1).map(String::as_str).unwrap_or("config")
                                    ),
                                    rc_core::config_history::unix_now(),
                                    baseline_digest.as_deref(),
                                ) {
                                    Err(Failure::failed(
                                        format!("settings save failed: {error}"),
                                        "config.save",
                                    ))
                                } else if json {
                                    println!(
                                        "{}",
                                        serde_json::to_string_pretty(
                                            &json!({"ok": true, "receipt": receipt})
                                        )
                                        .unwrap()
                                    );
                                    Ok(())
                                } else {
                                    println!(
                                        "Applied {} change(s); revision {:x} -> {:x}",
                                        receipt.changes.len(),
                                        receipt.before_revision,
                                        receipt.after_revision
                                    );
                                    Ok(())
                                }
                            }
                            Err(error) => Err(Failure::failed(error.to_string(), "config.stale")),
                        }
                    }
                }
                Err(error) => Err(Failure::failed(error.to_string(), "config.proposal")),
            }
        }
        _ => {
            eprintln!(
                "usage: rcommander config list|search <intent>|inspect <step>|diagnose <step>|preview <step> <json-value>|apply <step> <json-value> [--target=<id>] [--level=simple|advanced|full] [--json] | history [--json] | inspect-history <version> [--json] | rollback <version> [--keys=key1,key2] [--json]"
            );
            return EXIT_USAGE;
        }
    };
    match result {
        Ok(()) => EXIT_OK,
        Err(failure) => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &json!({"ok": false, "error": failure.message, "code": failure.code})
                    )
                    .unwrap()
                );
            } else {
                eprintln!("rcommander config: {}", failure.message);
            }
            failure.exit
        }
    }
}
