//! Milestone 2C acceptance tests: agent-facing provider inspection, diagnosis, Setup Guide,
//! resource inspection and typed repair proposals.
//!
//! Everything here is offline and deterministic: profiles, workspaces and engine fixtures are
//! temporary directories, the only network endpoint is an in-process loopback fixture that must
//! receive zero requests, and no real provider, paid inference, model download or engine is used.

use rc_core::audit::AuditLog;
use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::model_catalog::{Capability, ModelProfile};
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_runtime::agent_provider_tools::{
    AgentRepairProposal, ProposalProblem, ProposalReviewError, ProviderAgentTool, SCHEMA_VERSION,
};
use rc_runtime::resource_coordination::ReservationRequest;
use rcommander::i18n::TranslatorStrings;
use rcommander::model::Model;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{JoinHandle, sleep};
use std::time::Duration;

// ---------------------------------------------------------------------------
// Deterministic loopback fixture: counts every request; answers are never needed because a
// passive 2C tool must not contact it at all.
// ---------------------------------------------------------------------------

struct CountingServer {
    base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl CountingServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture");
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_requests = requests.clone();
        let thread_stop = stop.clone();
        let handle = std::thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut first = String::new();
                        let _ = reader.read_line(&mut first);
                        thread_requests
                            .lock()
                            .unwrap()
                            .push(first.trim().to_string());
                        let mut drain = [0u8; 1024];
                        let _ = stream.set_nonblocking(true);
                        while let Ok(count) = stream.read(&mut drain) {
                            if count == 0 {
                                break;
                            }
                        }
                        let _ = stream.write_all(
                            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        let _ = stream.flush();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            base_url: format!("http://127.0.0.1:{port}/v1"),
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

impl Drop for CountingServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

// ---------------------------------------------------------------------------
// Profile fixture
// ---------------------------------------------------------------------------

struct Fixture {
    profile: tempfile::TempDir,
    engine_dir: tempfile::TempDir,
    server: CountingServer,
    model: Model,
}

fn settings_for(server: &str, engine: &Path) -> Settings {
    let mut settings = Settings {
        language: "en".into(),
        ..Settings::default()
    };
    settings.agent.allow_remote_models = false;
    let mut connections = vec![
        ProviderConnection {
            id: "ollama-main".into(),
            kind: ProviderKind::Ollama,
            base_url: "http://127.0.0.1:11434".into(),
            ..ProviderConnection::default()
        },
        ProviderConnection {
            id: "ollama-broken".into(),
            kind: ProviderKind::Ollama,
            base_url: "not-a-valid-url".into(),
            ..ProviderConnection::default()
        },
        ProviderConnection {
            id: "strata-desktop".into(),
            kind: ProviderKind::Strata,
            base_url: "http://127.0.0.1:8080".into(),
            ..ProviderConnection::default()
        },
        ProviderConnection {
            id: "lmx-local".into(),
            kind: ProviderKind::LocalMaxxer,
            base_url: String::new(),
            executable: Some(engine.join("lmx-engine.exe").display().to_string()),
            models_dir: Some(engine.join("models").display().to_string()),
            ..ProviderConnection::default()
        },
        ProviderConnection {
            id: "generic".into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: server.to_string(),
            manual_models: vec!["small".into()],
            dynamic_models: Some(false),
            requires_auth: Some(false),
            ..ProviderConnection::default()
        },
        ProviderConnection {
            id: "needs-key".into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: "https://example.invalid/v1".into(),
            requires_auth: Some(true),
            manual_models: vec!["small".into()],
            ..ProviderConnection::default()
        },
        ProviderConnection {
            id: "leaky-url".into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: "https://user:fixture-password@example.invalid/v1?token=fixture-token".into(),
            manual_models: vec!["small".into()],
            ..ProviderConnection::default()
        },
    ];
    // Two instances of the same kind are independent entries with stable ids.
    connections.push(ProviderConnection {
        id: "ollama-second".into(),
        kind: ProviderKind::Ollama,
        base_url: "http://127.0.0.1:11435".into(),
        ..ProviderConnection::default()
    });
    settings.agent.model_catalog.connections = connections;
    settings.agent.model_catalog.models = vec![
        ModelProfile {
            id: "generic:small".into(),
            connection_id: "generic".into(),
            model_id: "small".into(),
            enabled: true,
            capabilities: [Capability::Text].into_iter().collect(),
            context_tokens: None,
            ..ModelProfile::default()
        },
        ModelProfile {
            id: "lmx-local:qwen-fixture".into(),
            connection_id: "lmx-local".into(),
            model_id: "qwen-fixture".into(),
            enabled: true,
            capabilities: [Capability::Text].into_iter().collect(),
            ..ModelProfile::default()
        },
        ModelProfile {
            id: "generic-secret:hidden".into(),
            connection_id: "needs-key".into(),
            model_id: "small".into(),
            enabled: true,
            capabilities: [Capability::Text].into_iter().collect(),
            ..ModelProfile::default()
        },
    ];
    settings
}

fn boot(profile: &Path, workspace: &Path, settings: Settings) -> Model {
    let locale_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let strings = TranslatorStrings::discover(&locale_dir, "en");
    Model::boot_in_profile(
        profile,
        settings,
        Box::new(strings),
        Location::local(workspace),
        Location::local(workspace),
    )
}

fn fixture() -> Fixture {
    let server = CountingServer::start();
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let engine_dir = tempfile::tempdir().unwrap();
    // A local engine fixture that must never be started: one executable file and one model file.
    std::fs::write(engine_dir.path().join("lmx-engine.exe"), b"fixture-only").unwrap();
    std::fs::create_dir_all(engine_dir.path().join("models")).unwrap();
    std::fs::write(
        engine_dir.path().join("models").join("qwen-fixture.gguf"),
        b"fixture model bytes",
    )
    .unwrap();
    let settings = settings_for(&server.base_url, engine_dir.path());
    settings
        .save(&profile.path().join("settings.toml"))
        .unwrap();
    let mut model = boot(profile.path(), workspace.path(), settings);
    model.set_audit(AuditLog::new(profile.path().join("audit.log"), true));
    Fixture {
        profile,
        engine_dir,
        server,
        model,
    }
}

fn grant_all_reads(model: &mut Model) {
    for permission in rc_core::agent_tools::AgentToolPermission::READ_ONLY {
        assert!(model.grant_agent_tool_permission(permission).is_some());
    }
}

fn call(model: &Model, tool: ProviderAgentTool, arguments: Value) -> Value {
    let response = model.call_provider_agent_tool(tool, &arguments);
    assert_eq!(response["schema_version"], SCHEMA_VERSION, "{response}");
    assert_eq!(response["tool"], tool.tool_name());
    assert_eq!(response["passive"], true);
    response
}

fn cli_json(profile: &Path, args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_rcommander"))
        .args(args)
        .env("RCOMMANDER_CONFIG_DIR", profile)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?} failed: stderr={} stdout={}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn snapshot_tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .to_string();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.push((relative, std::fs::read(&path).unwrap_or_default()));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

// ---------------------------------------------------------------------------
// A, B, K, L: authorized inventory with multiple instances; equivalent facts through CLI and
// agent tools; unknown stays unknown; LocalMaxxer/Ollama/Strata/generic behave consistently.
// ---------------------------------------------------------------------------

#[test]
fn inventory_and_inspection_cover_multiple_instances_and_match_the_cli_facts() {
    let mut fx = fixture();
    grant_all_reads(&mut fx.model);
    let profile_path = fx.profile.path();

    // A: inventory lists every authorized instance with stable ids and passive statuses.
    let inventory = call(
        &fx.model,
        ProviderAgentTool::Inventory,
        json!({ "detail": "full" }),
    );
    assert_eq!(inventory["status"], "ok", "{inventory}");
    let rows = inventory["data"]["connections"].as_array().unwrap();
    let ids: Vec<&str> = rows
        .iter()
        .map(|row| row["connection_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        vec![
            "ollama-main",
            "ollama-broken",
            "strata-desktop",
            "lmx-local",
            "generic",
            "needs-key",
            "leaky-url",
            "ollama-second"
        ]
    );
    let row = |id: &str| rows.iter().find(|row| row["connection_id"] == id).unwrap();
    assert_eq!(row("ollama-main")["availability"], "unknown");
    assert_eq!(row("ollama-second")["availability"], "unknown");
    assert_eq!(row("ollama-broken")["availability"], "unavailable");
    assert_eq!(
        row("ollama-broken")["availability_reason_code"],
        "configuration_invalid"
    );
    assert_eq!(row("needs-key")["availability"], "unavailable");
    assert_eq!(
        row("needs-key")["availability_reason_code"],
        "credential_missing"
    );
    assert_eq!(
        row("leaky-url")["availability_reason_code"],
        "configuration_invalid"
    );
    assert_eq!(row("lmx-local")["local"], true);
    assert_eq!(row("lmx-local")["kind"], "localmaxxer");
    assert_eq!(row("strata-desktop")["kind"], "strata");
    let inventory_text = inventory.to_string();
    assert!(
        !inventory_text.contains("fixture-password"),
        "{inventory_text}"
    );
    assert!(
        !inventory_text.contains("fixture-token"),
        "{inventory_text}"
    );
    assert!(
        !inventory_text.contains("lmx-engine.exe"),
        "{inventory_text}"
    );

    // B + L: inspect each connection; declared/verified and evidence match the CLI's capabilities
    // report for the same authorized input, with presentation differences only.
    for (connection, model) in [
        ("generic", Some("generic:small")),
        ("ollama-main", None),
        ("strata-desktop", None),
        ("lmx-local", Some("lmx-local:qwen-fixture")),
        ("needs-key", None),
        ("leaky-url", None),
    ] {
        let mut arguments = json!({ "connection": connection, "detail": "full" });
        if let Some(model) = model {
            arguments["model"] = json!(model);
        }
        let inspect = call(&fx.model, ProviderAgentTool::Inspect, arguments);
        assert_eq!(inspect["status"], "ok", "{connection}: {inspect}");
        let data = &inspect["data"];
        assert_eq!(data["passive"], true);
        let mut cli_args = vec!["providers", "capabilities", connection];
        if let Some(model) = model {
            cli_args.push(model);
        }
        cli_args.push("--json");
        let cli = cli_json(profile_path, &cli_args);
        assert_eq!(cli["ok"], true);
        assert_eq!(cli["passive"], true);
        assert_eq!(data["connection_id"], cli["connection"]);
        assert_eq!(data["kind"], cli["kind"]);
        let cli_rows = cli["operations"].as_array().unwrap();
        let agent_rows = data["operations"].as_array().unwrap();
        assert_eq!(
            agent_rows.len(),
            cli_rows.len(),
            "{connection}: agent rows cover the same operations"
        );
        for cli_row in cli_rows {
            let operation = cli_row["operation"].as_str().unwrap();
            let agent_row = agent_rows
                .iter()
                .find(|row| row["operation"] == operation)
                .unwrap_or_else(|| panic!("{connection}: missing operation {operation}"));
            assert_eq!(
                agent_row["verified"], cli_row["verified"],
                "{connection} {operation}"
            );
            assert_eq!(
                agent_row["verification"], cli_row["verification"],
                "{connection} {operation}"
            );
            assert_eq!(
                agent_row["declared"]["provenance"], cli_row["provenance"],
                "{connection} {operation}"
            );
            assert_eq!(
                agent_row["declared"]["adapter_implementation"], cli_row["adapter_implementation"],
                "{connection} {operation}"
            );
            assert_eq!(agent_row["next_step"], cli_row["next_step"]);
            assert_eq!(agent_row["model_specific"], cli_row["model_specific"]);
            assert_eq!(
                agent_row["declared"]["model_declared_support"],
                cli_row["model_declared_support"]
            );
        }
        // Diagnosis facts and stages are the same facts the CLI reports.
        let mut diagnosis_args = vec!["providers", "diagnosis", connection];
        if let Some(model) = model {
            diagnosis_args.push(model);
        }
        diagnosis_args.push("--json");
        let cli_diagnosis = cli_json(profile_path, &diagnosis_args);
        let mut tool_args = json!({ "connection": connection });
        if let Some(model) = model {
            tool_args["model"] = json!(model);
        }
        let diagnosis = call(&fx.model, ProviderAgentTool::Diagnose, tool_args);
        assert_eq!(diagnosis["status"], "ok", "{connection}: {diagnosis}");
        let diagnosis_data = &diagnosis["data"];
        assert_eq!(
            diagnosis_data["first_blocker"],
            cli_diagnosis["first_blocker"]
        );
        assert_eq!(diagnosis_data["summary_key"], cli_diagnosis["summary_key"]);
        assert_eq!(
            diagnosis_data["independent_issues"],
            cli_diagnosis["independent_issues"]
        );
        assert_eq!(diagnosis_data["next_action"], cli_diagnosis["next_action"]);
        // Live memory readings may move between the tool call and the CLI subprocess; every
        // other fact must be identical.
        let stable = |facts: &Value| {
            let mut copy = facts.clone();
            if let Some(object) = copy.as_object_mut() {
                object.remove("ram_available_bytes");
                object.remove("vram_available_bytes");
            }
            copy
        };
        assert_eq!(
            stable(&diagnosis_data["facts"]),
            stable(&cli_diagnosis["facts"])
        );
        assert!(diagnosis_data["facts"]["ram_available_bytes"].is_number());
        assert!(
            diagnosis_data["facts"]
                .get("vram_available_bytes")
                .is_some()
        );
        assert_eq!(
            diagnosis_data["facts"].as_object().unwrap().len(),
            cli_diagnosis["facts"].as_object().unwrap().len()
        );
        let cli_stages = cli_diagnosis["stages"].as_array().unwrap();
        let agent_stages = diagnosis_data["stages"].as_array().unwrap();
        assert_eq!(agent_stages.len(), cli_stages.len());
        for (agent, cli_stage) in agent_stages.iter().zip(cli_stages) {
            assert_eq!(agent["id"], cli_stage["id"], "{connection}");
            assert_eq!(agent["title_key"], cli_stage["title_key"], "{connection}");
            assert_eq!(
                agent["status"], cli_stage["status"],
                "{connection} {}",
                cli_stage["id"]
            );
            assert_eq!(agent["detail_key"], cli_stage["detail_key"], "{connection}");
        }
    }

    // K: unknown size, price, context and VRAM remain explicitly unknown, not zero.
    let inspect = call(
        &fx.model,
        ProviderAgentTool::Inspect,
        json!({ "connection": "generic", "model": "generic:small", "detail": "full" }),
    );
    let model_view = &inspect["data"]["models"][0];
    assert_eq!(model_view["context_tokens"], Value::Null);
    assert_eq!(model_view["observed_context_tokens"], Value::Null);
    assert_eq!(model_view["size_bytes"], Value::Null);
    assert_eq!(model_view["price_known"], Value::Null);
    assert_eq!(inspect["data"]["model_state"]["loaded"], Value::Null);
    assert_eq!(inspect["data"]["model_state"]["actively_used"], Value::Null);

    // L: LocalMaxxer passive facts: executable and model directory exist, nothing was started.
    let lmx = call(
        &fx.model,
        ProviderAgentTool::Inspect,
        json!({ "connection": "lmx-local", "detail": "full" }),
    );
    assert_eq!(lmx["status"], "ok", "{lmx}");
    assert_eq!(lmx["data"]["endpoint"]["scope"], "native_process");
    assert!(!lmx.to_string().contains("lmx-engine.exe"));
    let lmx_diagnosis = call(
        &fx.model,
        ProviderAgentTool::Diagnose,
        json!({ "connection": "lmx-local" }),
    );
    let lmx_stages = lmx_diagnosis["data"]["stages"].as_array().unwrap();
    let program = lmx_stages
        .iter()
        .find(|stage| stage["id"] == "program_service")
        .unwrap();
    assert_eq!(program["status"], "ok", "{lmx_diagnosis}");
    // The executable fixture directory was not executed or modified.
    assert_eq!(
        std::fs::read(fx.engine_dir.path().join("lmx-engine.exe")).unwrap(),
        b"fixture-only"
    );
    assert_eq!(fx.server.request_count(), 0);
}

// ---------------------------------------------------------------------------
// B (guide): the agent's bounded traversal exposes the same chapters the CLI tree does.
// ---------------------------------------------------------------------------

#[test]
fn guide_traversal_is_bounded_and_exposes_the_same_tree_as_the_cli() {
    let mut fx = fixture();
    grant_all_reads(&mut fx.model);
    let cli = cli_json(fx.profile.path(), &["providers", "guide-tree", "--json"]);
    let cli_chapters = cli["chapters"].as_array().unwrap();
    let root_page = call(
        &fx.model,
        ProviderAgentTool::Guide,
        json!({ "level": "full", "limit": 50 }),
    );
    assert_eq!(root_page["status"], "ok");
    let mut seen: Vec<(String, String, String)> = Vec::new();
    let mut stack: Vec<String> = root_page["data"]["chapters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chapter| chapter["id"].as_str().unwrap().to_string())
        .collect();
    let mut visited = std::collections::BTreeSet::new();
    while let Some(id) = stack.pop() {
        if !visited.insert(id.clone()) {
            continue;
        }
        assert!(visited.len() < 200, "traversal terminates");
        let detail = call(
            &fx.model,
            ProviderAgentTool::Guide,
            json!({ "chapter": id, "level": "full" }),
        );
        assert_eq!(detail["status"], "ok", "{id}: {detail}");
        let chapter = &detail["data"]["chapter"];
        seen.push((
            chapter["id"].as_str().unwrap().to_string(),
            chapter["status"].as_str().unwrap().to_string(),
            chapter["next_action"].as_str().unwrap().to_string(),
        ));
        for child in detail["data"]["children"].as_array().unwrap() {
            stack.push(child["id"].as_str().unwrap().to_string());
        }
    }
    let cli_facts: Vec<(String, String, String)> = cli_chapters
        .iter()
        .map(|chapter| {
            (
                chapter["id"].as_str().unwrap().to_string(),
                chapter["status"].as_str().unwrap().to_string(),
                chapter["next_action"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let mut seen_sorted = seen.clone();
    seen_sorted.sort();
    let mut cli_sorted = cli_facts.clone();
    cli_sorted.sort();
    assert_eq!(
        seen_sorted, cli_sorted,
        "progressive traversal covers exactly the CLI tree"
    );
    // Pages are bounded even when a large level is requested.
    let first_page = call(
        &fx.model,
        ProviderAgentTool::Guide,
        json!({ "level": "full", "limit": 3 }),
    );
    assert_eq!(first_page["data"]["chapters"].as_array().unwrap().len(), 3);
    assert!(first_page["data"]["next_cursor"].is_string());
    let second_page = call(
        &fx.model,
        ProviderAgentTool::Guide,
        json!({
            "level": "full",
            "limit": 3,
            "cursor": first_page["data"]["next_cursor"]
        }),
    );
    assert_eq!(second_page["data"]["chapters"].as_array().unwrap().len(), 3);
    assert_ne!(
        first_page["data"]["chapters"][0]["id"],
        second_page["data"]["chapters"][0]["id"]
    );
    // Reading one chapter does not return the whole catalogue, and includes its children.
    let chapter = call(
        &fx.model,
        ProviderAgentTool::Guide,
        json!({ "chapter": "ai.services" }),
    );
    assert_eq!(chapter["status"], "ok");
    assert!(chapter["data"]["children"].as_array().unwrap().len() < cli_chapters.len());
    assert!(chapter["data"].get("chapters").is_none());
    // Simple level withholds full-level chapters.
    let simple = call(
        &fx.model,
        ProviderAgentTool::Guide,
        json!({ "level": "simple" }),
    );
    assert!(
        !simple["data"]["chapters"]
            .as_array()
            .unwrap()
            .iter()
            .any(|chapter| chapter["id"] == "ai.history")
    );
}

// ---------------------------------------------------------------------------
// C, G, H: unauthorized agent gets no protected information; secrets never appear; passive tools
// cause zero provider requests, inference, downloads or configuration changes.
// ---------------------------------------------------------------------------

#[test]
fn unauthorized_agent_gets_no_protected_data_and_passive_tools_change_nothing() {
    let mut fx = fixture();
    let settings_path = fx.profile.path().join("settings.toml");
    let evidence_path = fx.profile.path().join("provider-evidence.json");
    let before_engine = snapshot_tree(fx.engine_dir.path());
    let before_connections = fx.model.settings.agent.model_catalog.connections.clone();
    let before_models = fx.model.settings.agent.model_catalog.models.clone();

    // C: without any grant, every tool is denied with no data and no protected content.
    for tool in ProviderAgentTool::ALL {
        let arguments = match tool {
            ProviderAgentTool::Inventory
            | ProviderAgentTool::Guide
            | ProviderAgentTool::Resources => json!({}),
            _ => json!({ "connection": "generic" }),
        };
        let response = call(&fx.model, tool, arguments);
        assert_eq!(response["status"], "denied", "{tool:?}: {response}");
        assert_eq!(response["reason_code"], "permission_required");
        assert!(response["data"].is_null());
        let text = response.to_string();
        for forbidden in [
            "fixture-password",
            "fixture-token",
            "example.invalid",
            "lmx-engine.exe",
            "http://127.0.0.1:11434",
        ] {
            assert!(
                !text.contains(forbidden),
                "{tool:?} leaked {forbidden}: {text}"
            );
        }
    }
    // A grant scoped to one connection does not expose another connection.
    fx.model
        .grant_agent_tool_permission(rc_core::agent_tools::AgentToolPermission::ProviderInspect);
    let allowed = call(
        &fx.model,
        ProviderAgentTool::Inspect,
        json!({ "connection": "generic" }),
    );
    assert_eq!(allowed["status"], "ok");
    fx.model
        .revoke_agent_tool_grant("agent-tool-provider.inspect");
    fx.model.settings.agent.agent_tool_grants.clear();
    fx.model
        .agent_tool_permissions()
        .replace_from_grants(Vec::new());
    fx.model.settings.save(&settings_path).unwrap();

    // Snapshot just before the passive calls, with all read grants in place.
    grant_all_reads(&mut fx.model);
    fx.model.settings.save(&settings_path).unwrap();
    let before_settings_bytes = std::fs::read(&settings_path).unwrap();
    let before_passive_revision = rc_runtime::configuration::revision(&fx.model.settings);

    // H: every passive tool runs authorized; none contacts the fixture, downloads, infers,
    // starts the engine, reserves memory or changes configuration/evidence.
    for (tool, arguments) in [
        (ProviderAgentTool::Inventory, json!({ "detail": "full" })),
        (
            ProviderAgentTool::Inspect,
            json!({ "connection": "generic", "model": "generic:small", "detail": "full" }),
        ),
        (
            ProviderAgentTool::Diagnose,
            json!({ "connection": "generic", "model": "generic:small" }),
        ),
        (
            ProviderAgentTool::Guide,
            json!({ "chapter": "ai.services" }),
        ),
        (ProviderAgentTool::Resources, json!({ "detail": "full" })),
        (
            ProviderAgentTool::ProposeRepair,
            json!({ "connection": "ollama-broken" }),
        ),
    ] {
        let response = call(&fx.model, tool, arguments);
        assert_eq!(response["status"], "ok", "{tool:?}: {response}");
    }
    // G: secrets, userinfo, credential values and sensitive paths never appear in any result.
    let all_results = format!(
        "{}{}{}{}{}{}",
        call(
            &fx.model,
            ProviderAgentTool::Inventory,
            json!({ "detail": "full" })
        ),
        call(
            &fx.model,
            ProviderAgentTool::Inspect,
            json!({ "connection": "needs-key", "detail": "full" })
        ),
        call(
            &fx.model,
            ProviderAgentTool::Diagnose,
            json!({ "connection": "needs-key" })
        ),
        call(
            &fx.model,
            ProviderAgentTool::ProposeRepair,
            json!({ "connection": "needs-key" })
        ),
        call(&fx.model, ProviderAgentTool::Resources, json!({})),
        call(
            &fx.model,
            ProviderAgentTool::Guide,
            json!({ "search": "key" })
        ),
    );
    for secret in [
        "fixture-password",
        "fixture-token",
        "user:fixture",
        "secret-wallet-value",
    ] {
        assert!(
            !all_results.contains(secret),
            "result leaked {secret}: {all_results}"
        );
    }
    assert_eq!(
        fx.server.request_count(),
        0,
        "no provider request may be made"
    );
    assert_eq!(
        rc_runtime::configuration::revision(&fx.model.settings),
        before_passive_revision,
        "no configuration may change"
    );
    assert_eq!(
        fx.model.settings.agent.model_catalog.connections,
        before_connections
    );
    assert_eq!(fx.model.settings.agent.model_catalog.models, before_models);
    assert!(
        !evidence_path.exists(),
        "no evidence may be written by a passive tool"
    );
    assert_eq!(
        snapshot_tree(fx.engine_dir.path()),
        before_engine,
        "the engine directory must be untouched"
    );
    assert_eq!(
        std::fs::read(&settings_path).unwrap(),
        before_settings_bytes,
        "settings.toml must be untouched by passive calls"
    );
    assert_eq!(
        fx.model
            .resource_coordinator
            .lock()
            .unwrap()
            .active()
            .count(),
        0
    );
}

// ---------------------------------------------------------------------------
// D, E, F: revocation before execution, revocation of a pending result, and out-of-grant refusal.
// ---------------------------------------------------------------------------

#[test]
fn revoked_permissions_are_enforced_before_execution_and_while_a_result_is_pending() {
    let mut fx = fixture();
    fx.model
        .grant_agent_tool_permission(rc_core::agent_tools::AgentToolPermission::ProviderInspect);
    fx.model.grant_agent_tool_permission(
        rc_core::agent_tools::AgentToolPermission::ProviderDiagnostics,
    );
    // D: revoked before execution.
    assert!(
        fx.model
            .revoke_agent_tool_grant("agent-tool-provider.inspect")
    );
    let inspect = call(
        &fx.model,
        ProviderAgentTool::Inspect,
        json!({ "connection": "generic" }),
    );
    assert_eq!(inspect["status"], "denied");
    assert_eq!(inspect["reason_code"], "grant_revoked");
    assert!(inspect["data"].is_null());

    // F: a connection-scoped grant cannot inspect a different connection.
    fx.model
        .agent_tool_permissions()
        .replace_from_grants(Vec::new());
    fx.model.agent_tool_permissions().grant(
        rc_core::agent_tools::AgentToolGrant::new(
            "g-only-generic",
            "only generic",
            &[rc_core::agent_tools::AgentToolPermission::ProviderInspect],
        )
        .connection("generic"),
    );
    let own = call(
        &fx.model,
        ProviderAgentTool::Inspect,
        json!({ "connection": "generic" }),
    );
    assert_eq!(own["status"], "ok");
    let outside = call(
        &fx.model,
        ProviderAgentTool::Inspect,
        json!({ "connection": "ollama-main" }),
    );
    assert_eq!(outside["status"], "denied");
    assert_eq!(outside["reason_code"], "target_out_of_scope");
    assert!(outside["data"].is_null());
    let outside_text = outside.to_string();
    assert!(!outside_text.contains("11434"), "{outside_text}");

    // E: a permission revoked after the work is computed and before the result is published
    // withholds the result and records the refusal.
    fx.model.agent_tool_permissions().grant(
        rc_core::agent_tools::AgentToolGrant::new(
            "g-diagnostics",
            "diagnostics",
            &[rc_core::agent_tools::AgentToolPermission::ProviderDiagnostics],
        )
        .any_connection(),
    );
    let context = fx.model.provider_tool_context();
    let response = rc_runtime::agent_provider_tools::call_tool_with_publish_hook(
        &context,
        ProviderAgentTool::Diagnose,
        &json!({ "connection": "ollama-broken" }),
        &mut || {
            assert!(fx.model.revoke_agent_tool_grant("g-diagnostics"));
        },
    );
    assert_eq!(response["status"], "denied", "{response}");
    assert_eq!(response["reason_code"], "grant_revoked");
    assert!(response["data"].is_null());
    let text = response.to_string();
    assert!(!text.contains("first_blocker"), "{text}");
    assert!(!text.contains("not-a-valid-url"), "{text}");
    // The subsequent call is refused immediately from the first check.
    let after = call(
        &fx.model,
        ProviderAgentTool::Diagnose,
        json!({ "connection": "ollama-broken" }),
    );
    assert_eq!(after["status"], "denied");
    assert_eq!(after["reason_code"], "grant_revoked");
    // Audit recorded the denial and the pending-result refusal.
    fx.model.drain_chat_audit();
    let notes: Vec<String> = fx
        .model
        .audit()
        .read()
        .into_iter()
        .filter(|event| event.operation == "provider-tool:provider.diagnostics")
        .map(|event| format!("{} {}", event.verdict.as_str(), event.note))
        .collect();
    assert!(
        notes
            .iter()
            .any(|note| note.contains("status=stale") && note.contains("reason=grant_revoked")),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .all(|note| !note.contains("first_blocker") && !note.contains("not-a-valid-url")),
        "{notes:?}"
    );
}

// ---------------------------------------------------------------------------
// F, I, J: proposals are typed, do not apply themselves, are bound to target/baseline/scope and
// a stale proposal is refused without effects; action-only proposals have no patch.
// ---------------------------------------------------------------------------

#[test]
fn repair_proposals_are_review_only_and_stale_or_out_of_scope_ones_have_no_effects() {
    let mut fx = fixture();
    // A globally invalid connection would make every configuration proposal fail validation;
    // keep this fixture to the two connections the test is about.
    fx.model
        .settings
        .agent
        .model_catalog
        .connections
        .retain(|connection| connection.id != "leaky-url");
    let clean_settings = fx.model.settings.clone();
    fx.model.grant_agent_tool_permission(
        rc_core::agent_tools::AgentToolPermission::ProviderRepairPropose,
    );
    let revision_before = rc_runtime::configuration::revision(&fx.model.settings);
    let response = call(
        &fx.model,
        ProviderAgentTool::ProposeRepair,
        json!({ "connection": "ollama-broken" }),
    );
    assert_eq!(response["status"], "ok", "{response}");
    assert_eq!(
        rc_runtime::configuration::revision(&fx.model.settings),
        revision_before,
        "preparing proposals changes nothing"
    );
    let entry = response["data"]["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "fix_endpoint")
        .unwrap_or_else(|| panic!("no fix_endpoint proposal: {response}"));
    assert_eq!(entry["change_type"], "configuration_patch");
    assert_eq!(entry["applies_automatically"], false);
    assert_eq!(entry["required_permission"], "owner_approval");
    assert_eq!(entry["status"], "proposed");
    let proposal: AgentRepairProposal = serde_json::from_value(json!({
        "proposal": entry["proposal"],
        "binding": entry["binding"],
    }))
    .unwrap();
    assert_eq!(proposal.binding.credential_generation, 0);
    assert_eq!(proposal.binding.baseline_revision, revision_before);

    // J: an action-only proposal has no configuration patch and applies nothing.
    let action = call(
        &fx.model,
        ProviderAgentTool::ProposeRepair,
        json!({ "connection": "needs-key" }),
    );
    let wallet_entry = action["data"]["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "open_wallet")
        .unwrap_or_else(|| panic!("no open_wallet proposal: {action}"));
    assert_eq!(wallet_entry["change_type"], "action_only");
    assert_eq!(wallet_entry["changes_configuration"], false);
    assert!(wallet_entry["proposal"]["config_patch"].is_null());
    let wallet: AgentRepairProposal = serde_json::from_value(json!({
        "proposal": wallet_entry["proposal"],
        "binding": wallet_entry["binding"],
    }))
    .unwrap();
    assert_eq!(
        fx.model.apply_agent_repair_proposal(&wallet),
        Ok(None),
        "action-only proposal has no configuration effect"
    );
    assert_eq!(
        rc_runtime::configuration::revision(&fx.model.settings),
        revision_before
    );
    // F: the repair grant is any-connection; scope it to one connection and check the other.
    fx.model.agent_tool_permissions().replace_from_grants(vec![
        rc_core::agent_tools::AgentToolGrant::new(
            "g-repair-scoped",
            "one connection",
            &[rc_core::agent_tools::AgentToolPermission::ProviderRepairPropose],
        )
        .connection("ollama-broken"),
    ]);
    let outside = call(
        &fx.model,
        ProviderAgentTool::ProposeRepair,
        json!({ "connection": "needs-key" }),
    );
    assert_eq!(outside["status"], "denied");
    assert_eq!(outside["reason_code"], "target_out_of_scope");
    assert!(outside["data"].is_null());

    // The proposal was prepared under the original grant, which the scoped replacement revoked.
    let revoked_before_stale = fx.model.apply_agent_repair_proposal(&proposal);
    assert!(
        matches!(
            revoked_before_stale,
            Err(ProposalReviewError::Invalid(
                ProposalProblem::PermissionRevoked
            ))
        ),
        "{revoked_before_stale:?}"
    );
    // Restore the original grant so the next check isolates configuration staleness.
    fx.model.agent_tool_permissions().grant(
        rc_core::agent_tools::AgentToolGrant::new(
            "agent-tool-provider.repair.propose",
            "repair",
            &[rc_core::agent_tools::AgentToolPermission::ProviderRepairPropose],
        )
        .any_connection(),
    );

    // I: a stale proposal (configuration changed after preparation) is rejected without effects.
    let mut newer = clean_settings.clone();
    let connection = newer
        .agent
        .model_catalog
        .connections
        .iter_mut()
        .find(|connection| connection.id == "ollama-broken")
        .unwrap();
    connection.base_url = "http://127.0.0.1:19999".into();
    fx.model.settings = newer;
    let before = rc_runtime::configuration::revision(&fx.model.settings);
    let stale = fx.model.apply_agent_repair_proposal(&proposal);
    assert!(
        matches!(
            stale,
            Err(ProposalReviewError::Invalid(
                ProposalProblem::ConnectionChanged
            )) | Err(ProposalReviewError::Invalid(
                ProposalProblem::ConfigurationChanged
            ))
        ),
        "{stale:?}"
    );
    assert_eq!(
        rc_runtime::configuration::revision(&fx.model.settings),
        before,
        "stale proposal must not change configuration"
    );
    assert_eq!(
        fx.model
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == "ollama-broken")
            .unwrap()
            .base_url,
        "http://127.0.0.1:19999"
    );
    // Revoking the grant also makes the (otherwise current) proposal unusable.
    fx.model.settings = clean_settings;
    let fresh = call(
        &fx.model,
        ProviderAgentTool::ProposeRepair,
        json!({ "connection": "ollama-broken" }),
    );
    let fresh_entry = fresh["data"]["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "fix_endpoint")
        .unwrap();
    let fresh_proposal: AgentRepairProposal = serde_json::from_value(json!({
        "proposal": fresh_entry["proposal"],
        "binding": fresh_entry["binding"],
    }))
    .unwrap();
    fx.model.agent_tool_permissions().revoke("g-repair-scoped");
    let revoked = fx.model.apply_agent_repair_proposal(&fresh_proposal);
    assert!(
        matches!(
            revoked,
            Err(ProposalReviewError::Invalid(
                ProposalProblem::PermissionRevoked
            ))
        ),
        "{revoked:?}"
    );
    assert_eq!(fx.server.request_count(), 0);
}

// ---------------------------------------------------------------------------
// M: resource inspection reports its process-local visibility scope and hides other workloads.
// ---------------------------------------------------------------------------

#[test]
fn resource_inspection_reports_process_local_scope_without_private_workloads() {
    let mut fx = fixture();
    grant_all_reads(&mut fx.model);
    let snapshot = fx.model.resource_snapshot();
    fx.model
        .resource_coordinator
        .lock()
        .unwrap()
        .admit(
            &snapshot,
            ReservationRequest {
                owner: "other-person".into(),
                agent: Some("other-agent".into()),
                workload_id: Some("private-workload".into()),
                provider: "ollama".into(),
                engine: "llama".into(),
                model: "small".into(),
                gpu_device: None,
                estimated_ram_bytes: 512_000_000,
                estimated_vram_bytes: 0,
                context_tokens: Some(2048),
                may_use_cpu: true,
            },
            1,
        )
        .unwrap();
    let summary = call(&fx.model, ProviderAgentTool::Resources, json!({}));
    assert_eq!(summary["status"], "ok", "{summary}");
    assert_eq!(
        summary["data"]["visibility"]["reservation_scope"],
        "process_local"
    );
    assert_eq!(
        summary["data"]["visibility"]["cross_process_reservations_visible"],
        false
    );
    assert_eq!(
        summary["data"]["visibility"]["coordinator_state_available"],
        true
    );
    assert_eq!(
        summary["data"]["estimated_reservations"]["active_reservations"],
        1
    );
    assert_eq!(
        summary["data"]["estimated_reservations"]["ram_reserved_by_rcommander_bytes"],
        512_000_000u64
    );
    assert_eq!(summary["data"]["reservations"].as_array().unwrap().len(), 0);
    let text = summary.to_string();
    for private in ["other-person", "other-agent", "private-workload"] {
        assert!(!text.contains(private), "leaked {private}: {text}");
    }
    assert!(summary["data"]["measured"]["ram_total_bytes"].is_object());
    assert!(matches!(
        summary["data"]["measured"]["vram_available_bytes"]["status"].as_str(),
        Some("measured" | "unknown")
    ));
    let full = call(
        &fx.model,
        ProviderAgentTool::Resources,
        json!({ "detail": "full" }),
    );
    let rows = full["data"]["reservations"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["model"], "small");
    assert_eq!(rows[0]["estimated_ram_bytes"], 512_000_000u64);
    assert!(!full.to_string().contains("private-workload"));
    // Reading resources never reserves, allocates, unloads, starts or stops anything.
    assert_eq!(
        fx.model
            .resource_coordinator
            .lock()
            .unwrap()
            .active()
            .count(),
        1
    );
    assert_eq!(fx.server.request_count(), 0);
}

// ---------------------------------------------------------------------------
// 2C.1: scoped owner grants, agent identity and independent configuration recovery with an
// unrelated invalid connection kept visible.
// ---------------------------------------------------------------------------

#[test]
fn owner_scoped_grants_agent_identity_and_independent_recovery_preserve_unrelated_invalid_state() {
    let mut fx = fixture();
    // Add a connection that makes the whole catalogue invalid today (empty base URL), unrelated
    // to the connection we ask the agent to repair.
    fx.model
        .settings
        .agent
        .model_catalog
        .connections
        .push(ProviderConnection {
            id: "catalog-broken".into(),
            kind: ProviderKind::Ollama,
            base_url: String::new(),
            ..ProviderConnection::default()
        });
    let baseline_findings = fx.model.settings.agent.model_catalog.validate_findings();
    assert!(baseline_findings.iter().any(|finding| {
        finding.code == "connection.invalid" && finding.subject == "catalog-broken"
    }));
    assert!(fx.model.settings.agent.model_catalog.validate().is_err());
    let before_settings = fx.model.settings.clone();

    // Single connection, single agent, expiring grant.
    let single_id = fx
        .model
        .grant_agent_tool_scope(
            &rcommander::model::agent_provider_tools::AgentToolGrantRequest {
                permissions: vec![rc_core::agent_tools::AgentToolPermission::ProviderRepairPropose],
                any_connection: false,
                connections: vec!["ollama-broken".into()],
                any_agent: false,
                agents: vec!["chat".into()],
                expires: Some(chrono::Local::now().timestamp() + 3600),
                label: "repair broken connection".into(),
            },
        )
        .expect("scoped grant created");
    // Multiple selected connections and explicit all-connections/all-agents grants are recorded
    // exactly as chosen, never broadened from a narrow request.
    let multi_id = fx
        .model
        .grant_agent_tool_scope(
            &rcommander::model::agent_provider_tools::AgentToolGrantRequest {
                permissions: vec![
                    rc_core::agent_tools::AgentToolPermission::ProviderInventory,
                    rc_core::agent_tools::AgentToolPermission::ProviderInspect,
                ],
                any_connection: false,
                connections: vec!["ollama-main".into(), "ollama-broken".into()],
                any_agent: true,
                agents: Vec::new(),
                expires: None,
                label: "two connections all agents".into(),
            },
        )
        .expect("multi-connection grant created");
    let all_id = fx
        .model
        .grant_agent_tool_scope(
            &rcommander::model::agent_provider_tools::AgentToolGrantRequest {
                permissions: vec![rc_core::agent_tools::AgentToolPermission::ResourceInspect],
                any_connection: true,
                connections: Vec::new(),
                any_agent: true,
                agents: Vec::new(),
                expires: None,
                label: "all connections all agents".into(),
            },
        )
        .expect("all-connection grant created");
    let grants = fx.model.agent_tool_grants();
    let single = grants.iter().find(|grant| grant.id == single_id).unwrap();
    assert_eq!(single.connections, vec!["ollama-broken".to_string()]);
    assert_eq!(single.agents, vec!["chat".to_string()]);
    assert!(!single.allow_any_connection && !single.allow_any_agent);
    let multi = grants.iter().find(|grant| grant.id == multi_id).unwrap();
    assert_eq!(
        multi.connections,
        vec!["ollama-main".to_string(), "ollama-broken".to_string()]
    );
    assert!(multi.allow_any_agent && !multi.allow_any_connection);
    let all = grants.iter().find(|grant| grant.id == all_id).unwrap();
    assert!(all.allow_any_connection && all.allow_any_agent);
    // Independent revocation: revoking one grant leaves the others in place.
    assert!(fx.model.revoke_agent_tool_grant(&multi_id));
    let after_revoke = fx.model.agent_tool_grants();
    assert!(
        after_revoke
            .iter()
            .any(|grant| grant.id == single_id && !grant.revoked)
    );
    assert!(
        after_revoke
            .iter()
            .any(|grant| grant.id == multi_id && grant.revoked)
    );
    assert!(
        after_revoke
            .iter()
            .any(|grant| grant.id == all_id && !grant.revoked)
    );
    assert!(fx.model.revoke_agent_tool_grant(&all_id));

    let proposal_baseline_revision = rc_runtime::configuration::revision(&fx.model.settings);
    // Propose a repair for ollama-broken although catalog-broken makes the whole catalogue
    // invalid: the unrelated baseline finding must not block the independent proposal.
    let response = call(
        &fx.model,
        ProviderAgentTool::ProposeRepair,
        json!({ "connection": "ollama-broken", "kind": "fix_endpoint" }),
    );
    assert_eq!(response["status"], "ok", "{response}");
    let proposals = response["data"]["proposals"].as_array().unwrap();
    assert!(!proposals.is_empty(), "independent repair is proposed");
    assert_eq!(
        fx.model.settings.agent.model_catalog.validate_findings(),
        baseline_findings,
        "proposing changed nothing"
    );
    let stored = fx.model.agent_repair_proposals();
    assert_eq!(stored.len(), proposals.len());
    let stored_proposal = stored
        .iter()
        .find(|entry| entry.proposal.proposal.connection_id == "ollama-broken")
        .expect("stored proposal");
    let proposal_id = stored_proposal.proposal.proposal.id.clone();
    assert_eq!(stored_proposal.proposal.binding.agent_id, "chat");
    assert_eq!(
        stored_proposal.proposal.binding.connection_id,
        "ollama-broken"
    );
    assert_eq!(
        stored_proposal.proposal.binding.serving_model_id,
        fx.model.current_serving_model_id()
    );

    // Approve by id: applies the exact typed proposal, keeps unrelated invalid state visible.
    let before_apply_settings = fx.model.settings.clone();
    let receipt = fx
        .model
        .approve_agent_repair_proposal(&proposal_id)
        .expect("owner approval applies")
        .expect("configuration patch receipt");
    assert_eq!(receipt.step_id, "ai.connection.url");
    let repaired = fx
        .model
        .settings
        .agent
        .model_catalog
        .connections
        .iter()
        .find(|connection| connection.id == "ollama-broken")
        .unwrap();
    assert_eq!(repaired.base_url, "http://127.0.0.1:11434");
    let unchanged_invalid = fx
        .model
        .settings
        .agent
        .model_catalog
        .connections
        .iter()
        .find(|connection| connection.id == "catalog-broken")
        .unwrap();
    let original_invalid = before_settings
        .agent
        .model_catalog
        .connections
        .iter()
        .find(|connection| connection.id == "catalog-broken")
        .unwrap();
    assert_eq!(unchanged_invalid, original_invalid);
    assert_eq!(
        fx.model.settings.agent.model_catalog.validate_findings(),
        baseline_findings,
        "the unrelated invalid connection remains visible and unchanged"
    );
    assert!(fx.model.settings.agent.model_catalog.validate().is_err());
    // Only the target connection's URL changed in the whole settings tree.
    let mut expected = before_apply_settings.clone();
    expected
        .agent
        .model_catalog
        .connections
        .iter_mut()
        .find(|connection| connection.id == "ollama-broken")
        .unwrap()
        .base_url = "http://127.0.0.1:11434".into();
    assert_eq!(fx.model.settings, expected);
    // Applied change is audited with agent and serving model separated, and no credentials.
    let events = fx.model.audit().read();
    let apply_event = events
        .iter()
        .find(|event| event.operation == "agent-repair:apply")
        .expect("apply audit event");
    assert_eq!(apply_event.origin, "agent:chat");
    assert!(apply_event.note.contains("agent=chat;"));
    assert!(apply_event.note.contains("model="));
    assert!(apply_event.note.contains("status=applied"));
    assert!(apply_event.note.contains("decision=owner"));
    assert!(!apply_event.note.to_lowercase().contains("not-a-valid-url"));
    assert!(!apply_event.note.contains("http://"));
    assert!(!apply_event.note.contains("http://127.0.0.1"));
    assert!(rc_core::audit::verify(&fx.profile.path().join("audit.log")).is_intact());

    // Revert restores the exact previous settings and leaves the unrelated invalid state visible.
    fx.model
        .revert_agent_repair_proposal(&proposal_id)
        .expect("owner revert");
    assert_eq!(
        rc_runtime::configuration::revision(&fx.model.settings),
        proposal_baseline_revision
    );
    assert_eq!(
        fx.model.settings.agent.model_catalog.validate_findings(),
        baseline_findings
    );
    // Passive guarantee: the loopback fixture received zero requests throughout.
    assert_eq!(fx.server.request_count(), 0);
}
