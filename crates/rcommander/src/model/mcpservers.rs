//! The MCP server registry in the model (Phase 16.31).
//!
//! One page of the options dialog shows every MCP server the owner configured: what it publishes
//! (tools with their danger, resources, prompts), what was remembered the last time it answered,
//! and how much it is trusted. This module is the part that is not drawing:
//!
//! * **discovery** — connect, read what the server publishes, remember it, and record the failure
//!   when it does not answer, so a broken server is shown with its reason instead of looking
//!   merely empty;
//! * **trust** — the three-level answer about a *peer* (`read-only`, `ask`, `trusted`), with the
//!   typed confirmation that trusting a peer needs;
//! * **a plain-language summary** — "3 read-only, 1 destructive, 1 nobody recognised" — so the
//!   page says what the situation is in words rather than in numbers alone.
//!
//! A new tool starts at the server's trust level, while changed definitions require review.

use super::{CommandOutcome, Model};
use rc_core::mcptools::{
    Danger, PromptRecord, PublishedTool, ResourceRecord, ServerRecord, TrustLevel,
};
#[cfg(test)]
use rc_network::egress::EgressBroker;
use rc_network::{
    egress::{LogicalDestination, Zone},
    http::StreamControl,
};
use serde_json::Value;
use std::sync::Arc;

/// What a discovery run needs from a connected server, so a test does not need a real one.
pub trait McpSession {
    /// The complete tool list the server published on this session.
    fn tools(&self) -> Result<Vec<Value>, String>;
    fn configuration_fingerprint(&self) -> Option<String> {
        None
    }
    fn resources(&mut self) -> Result<Vec<ResourceRecord>, String>;
    fn prompts(&mut self) -> Result<Vec<PromptRecord>, String>;
}

impl McpSession for rc_agent::McpClient {
    fn tools(&self) -> Result<Vec<Value>, String> {
        self.published_tools()
            .map(<[Value]>::to_vec)
            .map_err(str::to_string)
    }

    fn configuration_fingerprint(&self) -> Option<String> {
        Some(self.configuration().fingerprint())
    }

    fn resources(&mut self) -> Result<Vec<ResourceRecord>, String> {
        rc_agent::McpClient::list_resources(self)
            .map(|items| {
                items
                    .iter()
                    .map(|item| ResourceRecord {
                        uri: item
                            .get("uri")
                            .and_then(|value| value.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        name: item
                            .get("name")
                            .and_then(|value| value.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        mime_type: item
                            .get("mimeType")
                            .and_then(|value| value.as_str())
                            .unwrap_or_default()
                            .to_string(),
                    })
                    .filter(|resource| !resource.uri.is_empty())
                    .collect()
            })
            .map_err(|error| error.to_string())
    }

    fn prompts(&mut self) -> Result<Vec<PromptRecord>, String> {
        rc_agent::McpClient::list_prompts(self)
            .map(|items| {
                items
                    .iter()
                    .map(|item| PromptRecord {
                        name: item
                            .get("name")
                            .and_then(|value| value.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        description: item
                            .get("description")
                            .and_then(|value| value.as_str())
                            .unwrap_or_default()
                            .to_string(),
                    })
                    .filter(|prompt| !prompt.name.is_empty())
                    .collect()
            })
            .map_err(|error| error.to_string())
    }
}

/// Opens a session to one configured server.
///
/// The page's Discover button needs a connection; a test needs to not need one. Everything else
/// about discovery is the same code either way.
pub trait McpConnector: Send + Sync {
    fn connect(&self, server: &str) -> Result<Box<dyn McpSession>, String>;
}

/// The real connector: the MCP client for one configured server.
///
/// It carries the configurations rather than the settings, so the connect happens on whatever
/// thread calls it and the model is not borrowed for the duration of a process spawn.
#[derive(Default)]
pub struct ClientConnector {
    entries: Vec<rc_core::config::McpServerConfig>,
    proxy: rc_core::network::ProxySettings,
    /// A broker a test injected; it always wins over the application authority.
    #[cfg(test)]
    egress: Option<Arc<EgressBroker>>,
    /// The application's one egress authority, which owns the broker in production.
    app: Option<Arc<crate::model::egress::AppEgress>>,
}

impl ClientConnector {
    /// The connector for the servers in `settings`.
    pub fn from_settings(settings: &rc_core::config::Settings) -> ClientConnector {
        ClientConnector {
            entries: settings.agent.clients.clone(),
            proxy: settings.proxy.clone(),
            ..Self::default()
        }
    }

    /// A connector for one configuration over the application egress authority.
    pub(crate) fn for_authority(
        config: &rc_agent::McpClientConfig,
        authority: Arc<crate::model::egress::AppEgress>,
    ) -> Self {
        ClientConnector {
            entries: vec![rc_core::config::McpServerConfig {
                name: config.name.clone(),
                ..Default::default()
            }],
            proxy: rc_core::network::ProxySettings::Direct,
            app: Some(authority),
            #[cfg(test)]
            egress: None,
        }
    }

    pub(crate) fn for_model(model: &Model) -> Self {
        let mut connector = Self::from_settings(&model.settings);
        // Production authorizes through the application authority, which owns one
        // broker and one audit trail. No per-connection broker and no separate log.
        connector.app = Some(Arc::clone(&model.egress));
        connector
    }

    /// Use the owner's shared egress broker for these configured connections.
    #[cfg(test)]
    pub fn with_egress(mut self, broker: Arc<EgressBroker>) -> Self {
        self.egress = Some(broker);
        self
    }

    pub(crate) fn open_client(
        &self,
        config: &rc_agent::McpClientConfig,
        origin: &str,
        control: &StreamControl,
    ) -> Result<rc_agent::McpClient, rc_agent::McpError> {
        #[cfg(test)]
        if let Some(broker) = &self.egress {
            return rc_agent::McpClient::connect_with_egress(
                config,
                control.clone(),
                broker.clone(),
                origin,
            );
        }
        let rc_agent::Transport::Http { url, .. } = &config.transport else {
            return rc_agent::McpClient::connect_configured(config, control.clone(), origin);
        };
        let destination = LogicalDestination::parse(url)
            .map_err(|error| rc_agent::McpError::Transport(error.to_string()))?;
        let zone = if destination.host().is_localhost() {
            Zone::Loopback
        } else {
            match (destination.is_tls(), config.egress_zone.as_deref()) {
                (true, Some("public")) => Zone::Public,
                (true, Some("local")) => Zone::Local,
                _ => {
                    return Err(rc_agent::McpError::Transport(
                        "remote MCP needs an HTTPS endpoint and a saved egress zone".into(),
                    ));
                }
            }
        };
        // Without the application authority there is nothing that may authorize this
        // exchange: a private broker would be a grant the owner cannot see or revoke.
        let Some(app) = &self.app else {
            return Err(rc_agent::McpError::Transport(
                "this connector has no application egress authority; an HTTP MCP endpoint \
                 cannot authorize itself"
                    .into(),
            ));
        };
        let scope = rc_network::egress::OriginScope::from_url(&destination.normalized())
            .map_err(|error| rc_agent::McpError::Transport(error.to_string()))?;
        let broker = app
            .authorize_origin(scope, zone)
            .map_err(rc_agent::McpError::Transport)?;
        rc_agent::McpClient::connect_with_egress(config, control.clone(), broker, origin)
    }

    pub(crate) fn configuration(
        &self,
        server: &str,
    ) -> Result<rc_agent::McpClientConfig, &'static str> {
        use crate::ui::agent_panel::{config_from_entry, configured_name};

        let mut matches = self
            .entries
            .iter()
            .filter(|entry| configured_name(entry) == server);
        let entry = matches.next().ok_or("MCP server is not configured")?;
        if matches.next().is_some() {
            return Err("MCP server configuration is ambiguous");
        }
        config_from_entry(entry)
            .map(|config| config.with_proxy(self.proxy.clone()))
            .ok_or("MCP server configuration is invalid")
    }
}

impl McpConnector for ClientConnector {
    fn connect(&self, server: &str) -> Result<Box<dyn McpSession>, String> {
        let config = self.configuration(server)?;
        self.open_client(&config, "ui:mcp-discovery", &StreamControl::default())
            .map(|client| Box::new(client) as Box<dyn McpSession>)
            .map_err(|error| error.to_string())
    }
}

impl Model {
    /// Include configured servers before discovery so the options page can initiate it.
    pub fn mcp_servers(&self) -> Vec<ServerRecord> {
        let mut records = self.settings.agent.mcp_servers.clone();
        for entry in &self.settings.agent.clients {
            let name = crate::ui::agent_panel::configured_name(entry);
            if !name.trim().is_empty() && !records.iter().any(|record| record.server == name) {
                records.push(ServerRecord {
                    server: name.to_string(),
                    ..ServerRecord::default()
                });
            }
        }
        records.sort_by(|left, right| left.server.cmp(&right.server));
        records
    }

    /// Remember what one server publishes, given a session a caller opened.
    ///
    /// Tool approvals are tied to the definition and configuration. A failed
    /// `resources/list` or `prompts/list` is *not* a failed server: both
    /// capabilities are optional in MCP, so the lack of them is recorded as "publishes none".
    pub fn remember_discovery<S: McpSession + ?Sized>(
        &mut self,
        server: &str,
        session: &mut S,
    ) -> Result<usize, String> {
        let tools = PublishedTool::parse_list(&session.tools()?)?;
        let count = tools.len();
        let configuration = session.configuration_fingerprint();
        let resources = session.resources().unwrap_or_default();
        let prompts = session.prompts().unwrap_or_default();
        let mut record = self
            .mcp_catalogue(server)
            .cloned()
            .unwrap_or_else(|| ServerRecord {
                server: server.to_string(),
                ..ServerRecord::default()
            });
        record.merge_published(tools, configuration);
        record.resources = resources;
        record.prompts = prompts;
        // A successful run clears the previous failure: the page must not keep saying "cannot
        // reach it" after it answered.
        record.error = None;
        self.store_mcp_catalogue(record);
        Ok(count)
    }

    /// The connector discovery uses: the injected one in tests, the real client otherwise.
    pub fn mcp_connector(&self) -> std::sync::Arc<dyn McpConnector> {
        match &self.mcp_connector_override {
            Some(connector) => connector.clone(),
            None => std::sync::Arc::new(ClientConnector::for_model(self)),
        }
    }

    /// Ask one configured server what it publishes, and remember the answer.
    ///
    /// A server that does not answer keeps whatever was remembered and gains the reason it could
    /// not be reached; a server that answers has its catalogue refreshed and the reason cleared.
    /// Nothing is enabled by this: a new tool starts at the server's trust level, and a tool whose
    /// danger changed has to be answered again.
    pub fn discover_mcp_server(&mut self, server: &str) -> CommandOutcome {
        let connector = self.mcp_connector();
        let tools = match connector
            .connect(server)
            .and_then(|mut session| self.remember_discovery(server, &mut *session))
        {
            Ok(tools) => tools,
            Err(error) => {
                self.remember_discovery_failure(server, &error);
                let message = self.tf(
                    "mcp.discover_failed",
                    &[("server", server), ("reason", &error)],
                );
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let message = self.tf(
            "mcp.discovered",
            &[("server", server), ("tools", &tools.to_string())],
        );
        self.report(message);
        CommandOutcome::Ok
    }

    /// Record that a server could not be reached, keeping whatever was remembered before.
    pub fn remember_discovery_failure(&mut self, server: &str, error: impl Into<String>) {
        let error = error.into();
        let index = self
            .settings
            .agent
            .mcp_servers
            .iter()
            .position(|record| record.server == server);
        match index {
            Some(index) => {
                self.settings.agent.mcp_servers[index].error = Some(error);
            }
            None => self.settings.agent.mcp_servers.push(ServerRecord {
                server: server.to_string(),
                error: Some(error),
                ..ServerRecord::default()
            }),
        }
        self.settings_dirty = true;
    }

    /// Change how much one server is trusted.
    ///
    /// `trusted` needs the typed confirmation word, because it lets the server's writing tools run
    /// without a question; the two stricter levels never do.
    pub fn set_mcp_server_trust(
        &mut self,
        server: &str,
        level: TrustLevel,
        typed: &str,
    ) -> Result<TrustLevel, String> {
        let Some(index) = self
            .settings
            .agent
            .mcp_servers
            .iter()
            .position(|record| record.server == server)
        else {
            return Err(self.t("mcp.unknown_server").to_string());
        };
        let previous = self.settings.agent.mcp_servers[index].set_server_trust(level, typed)?;
        if previous != level {
            self.chat_stop();
        }
        self.settings_dirty = true;
        self.audit().record(
            &format!("mcp:{server}"),
            "policy",
            &format!("trust:{}", level.name()),
            "",
            rc_core::audit::Verdict::Approved,
            "the owner changed how much this server is trusted",
        );
        Ok(previous)
    }

    /// What one server holds, in words: tools by danger, resources and prompts, or its error.
    pub fn mcp_server_summary(&self, record: &ServerRecord) -> String {
        if let Some(error) = &record.error {
            return self.tf("mcp.server.error", &[("reason", error)]);
        }
        let count = |danger: Danger| {
            record
                .tools
                .iter()
                .filter(|tool| tool.dispatch_policy(record.trust).0 == danger)
                .count()
                .to_string()
        };
        let summary = self.tf(
            "mcp.server.summary",
            &[
                ("read", &count(Danger::ReadOnly)),
                ("write", &count(Danger::Mutating)),
                ("destroy", &count(Danger::Destructive)),
                ("unknown", &count(Danger::Unknown)),
                ("resources", &record.resources.len().to_string()),
                ("prompts", &record.prompts.len().to_string()),
            ],
        );
        // Whether this working context still holds the server's session is part of what the server
        // *is* right now: another message can continue the work only while it is live.
        match self
            .mcp_sessions()
            .iter()
            .find(|session| session.server == record.server)
        {
            Some(session) => format!(
                "{summary} {}",
                self.tf("mcp.session.live", &[("calls", &session.calls.to_string())])
            ),
            None => summary,
        }
    }

    /// The danger of a tool in the owner's language.
    pub fn mcp_danger_label(&self, danger: Danger) -> String {
        let key = match danger {
            Danger::ReadOnly => "mcp.danger.read",
            Danger::Mutating => "mcp.danger.mutate",
            Danger::Destructive => "mcp.danger.destroy",
            Danger::Unknown => "mcp.danger.unknown",
        };
        self.t(key)
    }

    /// Open the options dialog on the MCP page.
    pub fn open_mcp_page(&mut self) -> CommandOutcome {
        self.open_options_on(super::dialogs::OptionsTab::Mcp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::mcptools::ToolTrust;

    /// Fail when the loopback fixture listener accepted any connection.
    ///
    /// A non-blocking `accept` may report transient platform errors instead of `WouldBlock`
    /// (Windows resets a queued connection with `ConnectionAborted`, or the call is
    /// interrupted). Polling a short bounded window separates those transients from a genuine
    /// unexpected inbound connection without weakening the assertion.
    fn assert_no_connection_accepted(listener: &std::net::TcpListener) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
        loop {
            match listener.accept() {
                Ok((_stream, address)) => {
                    panic!("unexpected inbound connection from {address}")
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::Interrupted
                            | std::io::ErrorKind::ConnectionAborted
                            | std::io::ErrorKind::ConnectionReset
                    ) =>
                {
                    if std::time::Instant::now() >= deadline {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(error) => {
                    panic!("unexpected accept error while checking quiet listener: {error}")
                }
            }
        }
    }

    #[test]
    fn the_application_connector_never_falls_back_after_broker_denial() {
        use rc_network::egress::{EgressGrant, WebOperation};
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        use std::time::{Duration, Instant};

        for (limit, expected) in [
            (0, "egress.deny.no_grant"),
            (3, "egress.deny.requests"),
            (16, "egress.deny.grant_revoked"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url = format!(
                "http://{}/mcp?key=fixture-private-value",
                listener.local_addr().unwrap()
            );
            let audit_dir = tempfile::tempdir().unwrap();
            let audit_path = audit_dir.path().join("mcp.log");
            let broker = Arc::new(
                EgressBroker::new(
                    Arc::new(rc_core::policy::Policy::for_user_profile(None)),
                    Arc::new(rc_network::dns::SystemResolver),
                )
                .with_audit(rc_core::audit::AuditLog::new(&audit_path, true)),
            );
            if limit > 0 {
                broker
                    .grant(
                        EgressGrant::new("fixture", "application MCP", &[WebOperation::Mcp])
                            .origin_url(&url)
                            .zones(&[Zone::Loopback])
                            .requests(limit),
                    )
                    .unwrap();
            }
            let mut settings = Settings::default();
            settings
                .agent
                .clients
                .push(rc_core::config::McpServerConfig {
                    name: "fixture".into(),
                    transport: "http".into(),
                    url,
                    ..Default::default()
                });
            let connector = ClientConnector::from_settings(&settings).with_egress(broker.clone());
            if limit == 0 {
                let control = StreamControl::default();
                control.cancel();
                let config = connector.configuration("fixture").unwrap();
                let cancelled = connector
                    .open_client(&config, "ui:fixture", &control)
                    .unwrap_err();
                assert!(matches!(cancelled, rc_agent::McpError::Cancelled));
                let error = connector.connect("fixture").err().unwrap();
                assert!(error.contains(expected), "{error}");
                assert_no_connection_accepted(&listener);
                continue;
            }
            let (remaining, wait_remaining) = std::sync::mpsc::channel();
            let server = std::thread::spawn(move || {
                let until = Instant::now() + Duration::from_secs(5);
                for method in ["initialize", "notifications/initialized", "tools/list"] {
                    let mut socket = loop {
                        match listener.accept() {
                            Ok((socket, _)) => break socket,
                            Err(error)
                                if error.kind() == std::io::ErrorKind::WouldBlock
                                    && Instant::now() < until =>
                            {
                                std::thread::sleep(Duration::from_millis(5))
                            }
                            Err(error) => panic!("MCP fixture failed to accept: {error}"),
                        }
                    };
                    // A nonblocking listener can hand out a nonblocking socket on Windows;
                    // clear it before the fixture's blocking HTTP read (a load-dependent race).
                    socket.set_nonblocking(false).unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(30)))
                        .unwrap();
                    let mut reader = BufReader::new(&mut socket);
                    let mut length = 0;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                            break;
                        }
                        if let Some(size) = line.strip_prefix("Content-Length: ") {
                            length = size.trim().parse::<usize>().unwrap();
                        }
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    let message: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(message["method"], method);
                    let (status, body) = match method {
                        "initialize" => ("200 OK", serde_json::json!({"jsonrpc":"2.0","id":message["id"],"result":{"protocolVersion":"2025-06-18"}}).to_string()),
                        "tools/list" => ("200 OK", serde_json::json!({"jsonrpc":"2.0","id":message["id"],"result":{"tools":[]}}).to_string()),
                        _ => ("202 Accepted", String::new()),
                    };
                    write!(
                        socket,
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                }
                wait_remaining
                    .recv_timeout(Duration::from_secs(30))
                    .unwrap();
                assert_no_connection_accepted(&listener);
            });
            let mut client = connector.connect("fixture").unwrap();
            if limit > 3 {
                assert!(broker.revoke("fixture"));
            }
            assert!(client.resources().unwrap_err().contains(expected));
            drop(client);
            let reconnect = connector.connect("fixture").err().unwrap();
            assert!(reconnect.contains(expected), "{reconnect}");
            remaining.send(()).unwrap();
            server.join().unwrap();
            let budget = &broker.grants()[0];
            assert_eq!(budget.requests, 3);
            assert!(budget.bytes_used > 0);
            let audit = std::fs::read_to_string(&audit_path).unwrap();
            assert!(!audit.contains("fixture-private-value"));
            assert!(rc_core::audit::verify(&audit_path).is_intact());
        }
    }

    /// A session that publishes a fixed catalogue, without a server.
    struct FakeSession {
        tools: Vec<(String, String, String)>,
        resources: Result<Vec<ResourceRecord>, String>,
        prompts: Result<Vec<PromptRecord>, String>,
    }

    impl FakeSession {
        fn new(tools: &[&str]) -> FakeSession {
            FakeSession {
                tools: tools
                    .iter()
                    .map(|name| ((*name).to_string(), String::new(), "{}".to_string()))
                    .collect(),
                resources: Ok(Vec::new()),
                prompts: Ok(Vec::new()),
            }
        }
    }

    impl McpSession for FakeSession {
        fn tools(&self) -> Result<Vec<Value>, String> {
            Ok(self
                .tools
                .iter()
                .map(|(name, description, schema)| {
                    serde_json::json!({"name": name, "description": description,
                    "inputSchema": serde_json::from_str::<Value>(schema).unwrap()})
                })
                .collect())
        }

        fn resources(&mut self) -> Result<Vec<ResourceRecord>, String> {
            self.resources.clone()
        }

        fn prompts(&mut self) -> Result<Vec<PromptRecord>, String> {
            self.prompts.clone()
        }
    }

    fn model(dir: &std::path::Path) -> Model {
        // The real English pack, so a failed assertion shows the sentence a person would read.
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
        let mut model = Model::boot(
            Settings::default(),
            Box::new(strings),
            Location::local(dir),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model.set_audit(rc_core::audit::AuditLog::new(dir.join("audit.log"), true));
        model
    }

    #[test]
    fn discovery_remembers_tools_resources_and_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        let mut session = FakeSession::new(&["get_photo", "create_icon", "delete_photo"]);
        session.resources = Ok(vec![ResourceRecord {
            uri: "craft://catalog".into(),
            name: "Catalog".into(),
            mime_type: "application/json".into(),
        }]);
        session.prompts = Ok(vec![PromptRecord {
            name: "describe".into(),
            description: "Describe an image".into(),
        }]);
        assert_eq!(
            model
                .remember_discovery("photo-craft", &mut session)
                .unwrap(),
            3
        );
        let record = &model.mcp_servers()[0];
        assert_eq!(record.tools.len(), 3);
        assert_eq!(record.resources.len(), 1);
        assert_eq!(record.prompts.len(), 1);
        assert_eq!(record.error, None);
        // A new server is not trusted and its tools ask.
        assert_eq!(record.trust, TrustLevel::Ask);
        assert!(record.tools.iter().all(|tool| tool.trust == ToolTrust::Ask));
        // The summary counts what a person cares about.
        let summary = model.mcp_server_summary(record);
        assert!(summary.contains('1'), "{summary}");
    }

    #[test]
    fn a_server_that_publishes_no_prompts_is_not_a_broken_server() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        let mut session = FakeSession::new(&["get_photo"]);
        session.prompts = Err("method not found".into());
        model
            .remember_discovery("photo-craft", &mut session)
            .unwrap();
        let record = &model.mcp_servers()[0];
        assert!(record.prompts.is_empty());
        assert_eq!(
            record.error, None,
            "an optional capability is not a failure"
        );
    }

    #[test]
    fn a_failure_is_recorded_and_cleared_by_a_later_success() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        let mut session = FakeSession::new(&["get_photo"]);
        model
            .remember_discovery("photo-craft", &mut session)
            .unwrap();
        model.remember_discovery_failure("photo-craft", "connection refused");
        let record = &model.mcp_servers()[0];
        assert_eq!(record.error.as_deref(), Some("connection refused"));
        assert_eq!(record.tools.len(), 1, "what was remembered is kept");
        assert!(
            model
                .mcp_server_summary(record)
                .contains("connection refused"),
            "the page shows the reason"
        );
        model
            .remember_discovery("photo-craft", &mut session)
            .unwrap();
        assert_eq!(model.mcp_servers()[0].error, None);
    }

    #[test]
    fn trusting_a_server_needs_the_word_and_is_audited() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        let mut session = FakeSession::new(&["get_photo", "create_icon", "delete_photo"]);
        model
            .remember_discovery("photo-craft", &mut session)
            .unwrap();
        assert!(
            model
                .set_mcp_server_trust("photo-craft", TrustLevel::Trusted, "")
                .is_err()
        );
        assert_eq!(model.mcp_servers()[0].trust, TrustLevel::Ask);
        let previous = model
            .set_mcp_server_trust("photo-craft", TrustLevel::Trusted, "yes")
            .unwrap();
        assert_eq!(previous, TrustLevel::Ask);
        let record = &model.mcp_servers()[0];
        assert_eq!(record.trust, TrustLevel::Trusted);
        let reads = record
            .tools
            .iter()
            .find(|tool| tool.name == "get_photo")
            .unwrap();
        assert_eq!(
            reads.trust,
            ToolTrust::Allow,
            "a trusted server answers reads"
        );
        let destructive = record
            .tools
            .iter()
            .find(|tool| tool.name == "delete_photo")
            .unwrap();
        assert_eq!(
            destructive.trust,
            ToolTrust::Ask,
            "a destructive tool keeps its question even on a trusted server"
        );
        // Tightening to read-only needs no word and refuses the writes.
        model
            .set_mcp_server_trust("photo-craft", TrustLevel::ReadOnly, "")
            .unwrap();
        let record = &model.mcp_servers()[0];
        assert_eq!(
            record
                .tools
                .iter()
                .find(|tool| tool.name == "create_icon")
                .unwrap()
                .trust,
            ToolTrust::Deny
        );
        // Every change of trust is in the audit log.
        let events = model.audit().read();
        assert!(
            events
                .iter()
                .any(|event| event.target.starts_with("trust:"))
        );
    }

    /// A connector that answers with a fake session, or refuses.
    struct FakeConnector {
        tools: Vec<String>,
        error: Option<String>,
    }

    impl McpConnector for FakeConnector {
        fn connect(&self, _server: &str) -> Result<Box<dyn McpSession>, String> {
            match &self.error {
                Some(error) => Err(error.clone()),
                None => {
                    let mut session = FakeSession::new(&[]);
                    session.tools = self
                        .tools
                        .iter()
                        .map(|name| (name.clone(), String::new(), "{}".to_string()))
                        .collect();
                    Ok(Box::new(session))
                }
            }
        }
    }

    #[test]
    fn discovering_a_server_refreshes_its_catalogue() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        model.mcp_connector_override = Some(std::sync::Arc::new(FakeConnector {
            tools: vec!["get_photo".into(), "create_icon".into()],
            error: None,
        }));
        assert!(matches!(
            model.discover_mcp_server("photo-craft"),
            CommandOutcome::Ok
        ));
        let record = &model.mcp_servers()[0];
        assert_eq!(record.tools.len(), 2);
        assert_eq!(record.error, None);
        assert!(
            model.status.contains("2"),
            "the status line reports what was found: {}",
            model.status
        );
    }

    #[test]
    fn a_server_that_cannot_be_reached_keeps_what_was_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        model.mcp_connector_override = Some(std::sync::Arc::new(FakeConnector {
            tools: vec!["get_photo".into()],
            error: None,
        }));
        model.discover_mcp_server("photo-craft");
        // Now the server is gone.
        model.mcp_connector_override = Some(std::sync::Arc::new(FakeConnector {
            tools: Vec::new(),
            error: Some("connection refused".into()),
        }));
        assert!(matches!(
            model.discover_mcp_server("photo-craft"),
            CommandOutcome::Failed(_)
        ));
        let record = &model.mcp_servers()[0];
        assert_eq!(record.tools.len(), 1, "what it published last time is kept");
        assert_eq!(record.error.as_deref(), Some("connection refused"));
        assert!(
            model
                .last_error
                .clone()
                .unwrap_or_default()
                .contains("connection refused"),
            "the reason reaches the status line"
        );
    }

    #[test]
    fn the_offered_tools_follow_the_server_level() {
        use crate::model::toolchat::MAX_OFFERED_TOOLS;
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        let mut session = FakeSession::new(&["get_photo", "create_icon"]);
        model
            .remember_discovery("photo-craft", &mut session)
            .unwrap();
        // The built-in tools always lead the catalogue; these assertions are about the
        // configured server, so they count only its tools.
        let configured = |model: &crate::model::Model| {
            model
                .chat_tools()
                .into_iter()
                .filter(|tool| tool.server != rc_runtime::native::BUILTIN_SERVER)
                .collect::<Vec<_>>()
        };
        assert_eq!(configured(&model).len(), 2, "both are offered and both ask");
        model
            .set_mcp_server_trust("photo-craft", TrustLevel::ReadOnly, "")
            .unwrap();
        let offered = configured(&model);
        assert_eq!(
            offered.len(),
            1,
            "a write is not even offered on a read-only server"
        );
        assert_eq!(offered[0].tool, "get_photo");
        assert_eq!(offered[0].trust, ToolTrust::Allow);
        // The cap stays a cap.
        let mut big = FakeSession::new(
            &(0..MAX_OFFERED_TOOLS + 5)
                .map(|index| format!("get_item_{index}"))
                .collect::<Vec<String>>()
                .iter()
                .map(String::as_str)
                .collect::<Vec<&str>>(),
        );
        model.remember_discovery("big", &mut big).unwrap();
        assert_eq!(model.chat_tools().len(), MAX_OFFERED_TOOLS);
    }
}
