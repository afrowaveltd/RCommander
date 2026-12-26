//! Connects the environment wizard to the existing provider and MCP clients.

use super::ai_wizard::WizardTask;
use super::mcpservers::{ClientConnector, McpConnector};
use super::{CommandOutcome, Dialog, Model};
use rc_core::ai_configuration::uses_routed_chat;
use rc_core::config::Settings;
use rc_core::mcptools::PublishedTool;
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_core::quota::QuotaLedger;
use rc_llm::{Provider, StreamControl};
use rc_runtime::ai_diagnostics::{Diagnosis, Probe, Probes, Repair, RepairPlan, diagnose};
use rc_runtime::ai_setup::SetupError;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checks {
    pub models: bool,
    pub mcp: bool,
    pub remote: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DiagnosticsPage {
    Intro,
    Running {
        task: WizardTask<Diagnosis>,
        verifying: bool,
    },
    Results {
        verified: bool,
    },
    Review(Arc<RepairPlan>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct AiDiagnostics {
    pub checks: Checks,
    pub page: DiagnosticsPage,
    pub report: Option<Arc<Diagnosis>>,
    pub selected: Vec<Repair>,
    pub error: Option<SetupError>,
}

impl AiDiagnostics {
    pub fn poll(&mut self, model: &Model) {
        let DiagnosticsPage::Running { task, verifying } = &self.page else {
            return;
        };
        let Some(result) = task.poll() else { return };
        let verified = *verifying;
        let report = match result {
            Ok(report) => report,
            Err(error) => {
                self.error = Some(error);
                diagnose(
                    &model.settings.agent,
                    &Probes::default(),
                    None,
                    chrono::Local::now().timestamp(),
                )
            }
        };
        self.report = Some(Arc::new(report));
        self.page = DiagnosticsPage::Results { verified };
    }
}

impl Model {
    pub fn open_ai_diagnostics(&mut self) -> CommandOutcome {
        self.open_dialog(Dialog::AiDiagnostics(AiDiagnostics {
            checks: Checks {
                models: true,
                mcp: false,
                remote: false,
            },
            page: DiagnosticsPage::Intro,
            report: None,
            selected: Vec::new(),
            error: None,
        }));
        CommandOutcome::Ok
    }

    pub fn run_ai_diagnostics(&self, state: &mut AiDiagnostics, verifying: bool) {
        let checks = state.checks;
        let settings = self.settings.clone();
        let dir = self.config_dir();
        let provider = self.ai_provider.clone();
        let mcp = self.mcp_connector_override.clone();
        let credentials = self.provider_credentials(&settings.agent.model_catalog.connections);
        state.error = None;
        state.selected.clear();
        state.page = DiagnosticsPage::Running {
            task: WizardTask::start(Duration::from_secs(24), move |control| {
                let probes = collect_probes(
                    &settings,
                    checks,
                    provider.as_deref(),
                    mcp.as_deref(),
                    control,
                    credentials,
                );
                let ledger = QuotaLedger::load_in(dir, &settings.agent.model_catalog).ok();
                Ok(diagnose(
                    &settings.agent,
                    &probes,
                    ledger.as_ref(),
                    chrono::Local::now().timestamp(),
                ))
            }),
            verifying,
        };
    }

    pub fn review_ai_repairs(&self, state: &mut AiDiagnostics) {
        match RepairPlan::prepare(&self.settings.agent, &state.selected) {
            Ok(plan) => {
                state.error = None;
                state.page = DiagnosticsPage::Review(Arc::new(plan));
            }
            Err(error) => state.error = Some(error),
        }
    }

    pub fn apply_ai_repairs(&mut self, state: &mut AiDiagnostics) {
        let DiagnosticsPage::Review(plan) = &state.page else {
            return;
        };
        match plan.apply(&mut self.settings.agent) {
            Ok(()) => {
                self.mark_settings_dirty();
                self.run_ai_diagnostics(state, true);
            }
            Err(error) => state.error = Some(error),
        }
    }
}

fn collect_probes(
    settings: &Settings,
    checks: Checks,
    provider: Option<&dyn Provider>,
    mcp: Option<&dyn McpConnector>,
    control: &StreamControl,
    credentials: rc_runtime::dispatch::ProviderCredentials,
) -> Probes {
    let agent = &settings.agent;
    let mut probes = Probes::default();
    let until = Instant::now() + Duration::from_secs(17);
    let expired = || control.is_cancelled() || Instant::now() >= until;
    let allow_remote = checks.remote && agent.allow_remote_models;
    let permitted = |connection: &ProviderConnection| connection.looks_local() || allow_remote;
    if checks.models {
        let backend = rc_runtime::LlmBackend {
            timeout: Some(Duration::from_secs(2)),
            proxy: settings.proxy.clone(),
            credentials,
            ..rc_runtime::LlmBackend::default()
        };
        let list = |connection: &ProviderConnection| {
            if connection.validate().is_err() {
                return Probe::Failed;
            }
            let result = if let Some(provider) = provider.filter(|provider| {
                provider.base_url().trim_end_matches('/')
                    == connection.base_url.trim_end_matches('/')
            }) {
                rc_runtime::model_verification::list_models(provider)
            } else {
                rc_runtime::model_verification::list_models(
                    backend.provider_for_connection(connection).as_ref(),
                )
            };
            match result {
                Ok(models) => Probe::Reached(models.into_iter().map(|model| model.id).collect()),
                Err(_) => Probe::Failed,
            }
        };
        if !uses_routed_chat(agent) && !expired() {
            let mut legacy = ProviderConnection::new("legacy", &agent.provider_url);
            if let Some(kind) = ProviderKind::parse(&agent.provider_kind) {
                legacy.kind = kind;
                if permitted(&legacy) {
                    probes.legacy = list(&legacy);
                }
            } else {
                probes.legacy = Probe::Failed;
            }
        }
        for (index, connection) in agent.model_catalog.connections.iter().enumerate() {
            if expired() {
                break;
            }
            if connection.enabled && permitted(connection) {
                probes.providers.insert(index, list(connection));
            }
        }
    }
    if checks.mcp {
        let connector = ClientConnector::from_settings(settings);
        for (index, entry) in agent.clients.iter().enumerate() {
            if expired() {
                break;
            }
            let name = crate::ui::agent_panel::configured_name(entry);
            let Ok(config) = connector.configuration(name) else {
                probes.mcp.insert(index, Probe::Failed);
                continue;
            };
            if let rc_agent::Transport::Http { url, .. } = &config.transport
                && !checks.remote
                && !ProviderConnection::new("probe", url).looks_local()
            {
                continue;
            }
            let tools = if let Some(connector) = mcp {
                connector.connect(name).map(|session| session.tools())
            } else {
                connector
                    .open_client(
                        &config.with_timeout_ms(2_000),
                        "ui:mcp-diagnostics",
                        &rc_llm::StreamControl::default(),
                    )
                    .map(|client| {
                        client
                            .published_tools()
                            .map(<[_]>::to_vec)
                            .map_err(str::to_string)
                    })
                    .map_err(|error| error.to_string())
            };
            let result = match tools {
                Ok(tools) => Probe::Reached(
                    tools
                        .ok()
                        .and_then(|tools| PublishedTool::parse_list(&tools).ok())
                        .map(|tools| tools.len()),
                ),
                Err(_) => Probe::Failed,
            };
            probes.mcp.insert(index, result);
        }
    }
    probes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::mcpservers::McpSession;
    use rc_core::mcptools::{PromptRecord, ResourceRecord};
    use rc_llm::{ChatReply, ChatRequest, LlmError, Model};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Debug, Default)]
    struct MetadataOnly(AtomicUsize);

    impl Provider for MetadataOnly {
        fn kind(&self) -> &'static str {
            "ollama"
        }
        fn base_url(&self) -> &str {
            "http://model.example:11434"
        }
        fn list_models(&self) -> Result<Vec<Model>, LlmError> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(Vec::new())
        }
        fn chat(&self, _request: &ChatRequest) -> Result<ChatReply, LlmError> {
            panic!("diagnosis must not generate")
        }
    }

    #[derive(Default)]
    struct Peer(AtomicUsize);

    struct ToolList;

    impl McpSession for ToolList {
        fn tools(&self) -> Result<Vec<serde_json::Value>, String> {
            Ok(vec![
                serde_json::json!({"name": "fixture", "inputSchema": {"type": "object"}}),
            ])
        }
        fn resources(&mut self) -> Result<Vec<ResourceRecord>, String> {
            panic!("diagnosis only requests tools")
        }
        fn prompts(&mut self) -> Result<Vec<PromptRecord>, String> {
            panic!("diagnosis only requests tools")
        }
    }

    impl McpConnector for Peer {
        fn connect(&self, server: &str) -> Result<Box<dyn McpSession>, String> {
            assert_eq!(server, "fixture");
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(Box::new(ToolList))
        }
    }

    #[test]
    fn probes_require_remote_permission_and_explicit_mcp_selection() {
        let provider = MetadataOnly::default();
        let peer = Peer::default();
        let control = StreamControl::default();
        let mut settings = Settings::default();
        settings
            .agent
            .model_catalog
            .connections
            .push(rc_core::providers::ProviderConnection {
                kind: rc_core::providers::ProviderKind::parse(provider.kind())
                    .unwrap_or(rc_core::providers::ProviderKind::Ollama),
                ..ProviderConnection::new("remote", provider.base_url())
            });
        settings
            .agent
            .clients
            .push(rc_core::config::McpServerConfig {
                name: "fixture".into(),
                command: "fixture-command".into(),
                ..Default::default()
            });
        let mut checks = Checks {
            models: true,
            mcp: false,
            remote: true,
        };
        let skipped = collect_probes(
            &settings,
            checks,
            Some(&provider),
            Some(&peer),
            &control,
            Default::default(),
        );
        assert!(skipped.providers.is_empty());
        assert!(skipped.mcp.is_empty());
        assert_eq!(provider.0.load(Ordering::Relaxed), 0);
        assert_eq!(peer.0.load(Ordering::Relaxed), 0);

        settings.agent.allow_remote_models = true;
        checks.mcp = true;
        let allowed = collect_probes(
            &settings,
            checks,
            Some(&provider),
            Some(&peer),
            &control,
            Default::default(),
        );
        assert_eq!(provider.0.load(Ordering::Relaxed), 1);
        assert_eq!(peer.0.load(Ordering::Relaxed), 1);
        assert_eq!(allowed.providers.get(&0), Some(&Probe::Reached(Vec::new())));
        assert_eq!(allowed.mcp.get(&0), Some(&Probe::Reached(Some(1))));
    }
}
