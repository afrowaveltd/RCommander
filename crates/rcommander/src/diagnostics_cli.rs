//! Headless provider/resource diagnostics shared by the desktop UI and command line.
//!
//! This deliberately reads the owner's settings and performs only bounded, read-only queries:
//! listing configured connections/models, a local discovery handshake or resource measurement.
//! It never downloads models, runs expensive inference, reads secret values or initiates paid
//! remote calls. HTTP connections on a non-loopback host require an explicit `--allow-remote`.

use crate::i18n::TranslatorStrings;
use crate::model::Model;
use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile};
use rc_core::providers::{ProviderConnection, ProviderKind};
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
    connection: Option<String>,
}

/// Run a diagnostics subcommand. Returns `None` when `args` is not a diagnostics command.
pub fn run(args: &[String]) -> Option<i32> {
    let first = args.first()?.as_str();
    if !matches!(first, "providers" | "models" | "resources") {
        return None;
    }
    let (json, allow_remote, positional) = parse_flags(&args[1..]);
    let options = Options {
        json,
        allow_remote,
        connection: positional.first().cloned(),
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
        ("models", Some("list"), None) => models_list(&options),
        ("resources", Some("status"), None) => resources_status(&options),
        _ => {
            eprintln!(
                "usage: rcommander providers list|inspect <id>|test <id>|diagnose <id> [--json] [--allow-remote]\n\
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

fn parse_flags(args: &[String]) -> (bool, bool, Vec<String>) {
    let mut json = false;
    let mut allow_remote = false;
    let mut positional = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            "--allow-remote" => allow_remote = true,
            flag if flag.starts_with('-') => {
                eprintln!("rcommander: unknown option {flag}");
            }
            value => positional.push(value.to_string()),
        }
    }
    (json, allow_remote, positional)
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
    let settings = match Settings::load(&crate::paths::settings_path()) {
        Ok(settings) => settings,
        Err(error) if !crate::paths::settings_path().exists() => {
            let _ = error;
            Settings::default()
        }
        Err(error) => {
            return Err(Failure::failed(
                format!("cannot read settings: {error}"),
                "settings.invalid",
            ));
        }
    };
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
        "kind": connection.kind.label(),
        "enabled": connection.enabled,
        "endpoint": endpoint_text(connection),
        "native_process": connection.is_native_process(),
        "executable": connection.executable,
        "models_dir": connection.models_dir,
        "local": connection.looks_local(),
        "requires_credential": connection.needs_credential(),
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
    let listed = provider
        .list_models()
        .map_err(|error| Failure::failed(error.to_string(), "provider.unreachable"))?;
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
    }
    Ok(())
}
