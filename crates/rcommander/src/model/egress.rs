//! The application's one egress authority for outbound exchanges.
//!
//! Everything this application sends off the machine is authorized by an
//! [`rc_network::egress::EgressBroker`]. The research service builds its own for
//! the `rcommander mcp` process, but the interactive application has several
//! outbound consumers that must share **one** broker, one policy source and one
//! audit trail:
//!
//! * the agent panel's Connect button and tool discovery;
//! * the chat tool loop, which connects per call;
//! * a plugin manifest whose source is an MCP server;
//! * the MCP page's Discover action and the AI diagnostics page.
//!
//! Before this module each of those either minted a private broker from a
//! *default* policy or reached the endpoint without any broker at all. Both are
//! bypasses of the owner's decision: a grant nobody can see cannot be revoked,
//! and a policy nobody asked for is not the owner's policy.
//!
//! The two properties that matter are deliberately narrow:
//!
//! * **one authority** — the broker is created here, rebuilt only when the owner's
//!   policy changes, and handed to every consumer;
//! * **no implicit grant** — a grant for an MCP endpoint is registered for one
//!   exact origin and is visible and revocable on the security page.

use rc_core::audit::SharedAudit;
use rc_core::policy::Policy;
use rc_network::dns::SystemResolver;
use rc_network::egress::{EgressBroker, EgressGrant, OriginScope, WebOperation, Zone};
use std::sync::{Arc, Mutex, MutexGuard};

/// The application's single egress authority.
///
/// It owns one [`EgressBroker`] for the owner's current policy and hands it to
/// every outbound consumer. The broker is rebuilt only when the policy value
/// changes, so a session keeps one grant table, one budget and one audit trail,
/// and a policy change cannot be bypassed by a consumer that kept an old handle:
/// the panel and the chat already stop their sessions when the policy changes, and
/// the next exchange asks this type for the broker again.
pub struct AppEgress {
    audit: SharedAudit,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    policy: Option<Policy>,
    broker: Option<Arc<EgressBroker>>,
}

impl std::fmt::Debug for AppEgress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.lock();
        f.debug_struct("AppEgress")
            .field(
                "grants",
                &state.broker.as_ref().map(|broker| broker.grants().len()),
            )
            .finish_non_exhaustive()
    }
}

impl AppEgress {
    /// Build the authority over one audit trail.
    pub fn new(audit: SharedAudit) -> AppEgress {
        AppEgress {
            audit,
            state: Mutex::new(State::default()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // A panicking exchange must not turn every later authorization into a
        // denial of service, and the guarded value is a permission table.
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The broker for `policy`, rebuilding it exactly when the policy changed.
    pub fn broker(&self, policy: &Policy) -> Arc<EgressBroker> {
        let mut state = self.lock();
        if state.policy.as_ref() == Some(policy)
            && let Some(broker) = &state.broker
        {
            return Arc::clone(broker);
        }
        let broker = Arc::new(
            EgressBroker::new(Arc::new(policy.clone()), Arc::new(SystemResolver))
                .with_shared_audit(Arc::clone(&self.audit)),
        );
        state.policy = Some(policy.clone());
        state.broker = Some(Arc::clone(&broker));
        broker
    }

    /// The broker in force, for the security page and diagnostics.
    pub fn current(&self) -> Option<Arc<EgressBroker>> {
        self.lock().broker.clone()
    }

    /// Approve one exact endpoint origin for the MCP operation, once.
    ///
    /// The grant is registered on the application broker, so it appears on the
    /// security page and can be revoked; it is never re-created behind the owner's
    /// back on the next connection. The id is derived from the origin, so two
    /// configured servers on one origin share one bounded approval.
    pub fn authorize_origin(
        &self,
        broker: &Arc<EgressBroker>,
        scope: OriginScope,
        zone: Zone,
        purpose: &str,
    ) -> Result<(), String> {
        let id = grant_id(&scope);
        if broker.grants().iter().any(|grant| grant.id == id) {
            return Ok(());
        }
        broker
            .grant(
                EgressGrant::new(id, purpose, &[WebOperation::Mcp])
                    .origin(scope)
                    .zones(&[zone])
                    .requests(512)
                    .total_bytes(256 * 1024 * 1024),
            )
            .map_err(|error| error.to_string())
    }
}

/// A stable, bounded grant id for one approved origin.
fn grant_id(scope: &OriginScope) -> String {
    let described = scope.describe();
    let bounded: String = described.chars().take(96).collect();
    format!("app-mcp:{bounded}")
}

#[cfg(test)]
mod tests {
    use crate::model::Model;
    use rc_core::audit::AuditLog;
    use rc_core::config::{McpServerConfig, Settings};
    use rc_core::location::Location;
    use serde_json::{Value, json};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    /// A loopback MCP server that answers a complete HTTP session per connection.
    ///
    /// The HTTP transport opens one connection per message, so the fixture answers
    /// `initialize`, the `initialized` notification and `tools/list` in that order
    /// and then keeps the socket for a bounded time so a refused client is
    /// observable as "no connection at all".
    struct McpFixture {
        port: u16,
        connections: Arc<AtomicUsize>,
        stop: Arc<std::sync::atomic::AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl McpFixture {
        fn start() -> McpFixture {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            listener.set_nonblocking(true).unwrap();
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let connections = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&connections);
            let flag = Arc::clone(&stop);
            let handle = std::thread::spawn(move || {
                let until = Instant::now() + Duration::from_secs(20);
                while !flag.load(Ordering::Acquire) && Instant::now() < until {
                    let mut socket = match listener.accept() {
                        Ok((socket, _)) => socket,
                        Err(_) => {
                            std::thread::sleep(Duration::from_millis(3));
                            continue;
                        }
                    };
                    counter.fetch_add(1, Ordering::AcqRel);
                    socket
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut reader = BufReader::new(socket.try_clone().unwrap());
                    let mut length = 0_usize;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        if let Some(size) = line.strip_prefix("Content-Length: ") {
                            length = size.trim().parse().unwrap_or(0);
                        }
                    }
                    let mut body = vec![0_u8; length];
                    if reader.read_exact(&mut body).is_err() {
                        continue;
                    }
                    let message: Value = match serde_json::from_slice(&body) {
                        Ok(message) => message,
                        Err(_) => continue,
                    };
                    let method = message["method"].as_str().unwrap_or_default();
                    let (status, body) = match method {
                        "initialize" => (
                            "200 OK",
                            json!({
                                "jsonrpc": "2.0",
                                "id": message["id"],
                                "result": {
                                    "protocolVersion": "2025-06-18",
                                    "serverInfo": {"name": "fixture", "version": "1"},
                                    "capabilities": {}
                                }
                            })
                            .to_string(),
                        ),
                        "tools/list" => (
                            "200 OK",
                            json!({
                                "jsonrpc": "2.0",
                                "id": message["id"],
                                "result": {
                                    "tools": [{
                                        "name": "echo",
                                        "title": "Echo",
                                        "description": "Echo the argument back.",
                                        "inputSchema": {"type": "object", "properties": {}}
                                    }]
                                }
                            })
                            .to_string(),
                        ),
                        _ => ("202 Accepted", String::new()),
                    };
                    let _ = write!(
                        socket,
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            });
            McpFixture {
                port,
                connections,
                stop,
                handle: Some(handle),
            }
        }

        fn url(&self) -> String {
            format!("http://127.0.0.1:{}/mcp", self.port)
        }

        fn connections(&self) -> usize {
            self.connections.load(Ordering::Acquire)
        }
    }

    impl Drop for McpFixture {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn http_entry(url: &str) -> McpServerConfig {
        McpServerConfig {
            name: "fixture".into(),
            transport: "http".into(),
            url: url.to_string(),
            ..Default::default()
        }
    }

    /// A model whose profile lives in `dir`, with the audit trail pointed there too.
    fn model_at(dir: &Path, settings: Settings) -> Model {
        let mut model = Model::for_test(settings, Location::local(dir), Location::local(dir));
        model.config_dir_override = Some(dir.to_path_buf());
        model.set_audit(AuditLog::new(dir.join("audit.log"), true));
        model
    }

    /// A model whose owner permits network operations and an MCP endpoint.
    fn allowing_model(dir: &Path, url: &str) -> Model {
        let mut settings = Settings::default();
        settings.agent.profile = "user".into();
        settings.agent.audit = true;
        settings.agent.clients.push(http_entry(url));
        model_at(dir, settings)
    }

    /// A model whose owner put `mcp.http` on the deny list.
    ///
    /// The profile is `user`, which would otherwise grant the network operation, so
    /// the deny list is the only thing that can refuse this — exactly the owner
    /// decision a bypass would ignore.
    fn denying_model(dir: &Path, url: &str) -> Model {
        let mut settings = Settings::default();
        settings.agent.profile = "user".into();
        settings.agent.audit = true;
        settings.agent.deny_paths.push("mcp.http".into());
        settings.agent.clients.push(http_entry(url));
        model_at(dir, settings)
    }

    fn mcp_events(dir: &Path) -> Vec<rc_core::audit::Event> {
        AuditLog::new(dir.join("audit.log"), false)
            .read()
            .into_iter()
            .filter(|event| event.operation == "mcp.http")
            .collect()
    }

    fn stray_egress_logs(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("mcp-egress-"))
            .collect()
    }

    #[test]
    fn a_denied_policy_stops_production_mcp_discovery_without_a_connection() {
        let fixture = McpFixture::start();
        let dir = tempfile::tempdir().unwrap();
        let model = denying_model(dir.path(), &fixture.url());
        let Err(error) = model.mcp_connector().connect("fixture") else {
            panic!("a denied endpoint must not answer");
        };
        assert!(
            error.contains("deny") || error.contains("egress"),
            "{error}"
        );
        assert_eq!(
            fixture.connections(),
            0,
            "a denied discovery request reached the endpoint"
        );
    }

    #[test]
    fn a_denied_policy_stops_the_plugin_caller_without_a_connection() {
        let fixture = McpFixture::start();
        let dir = tempfile::tempdir().unwrap();
        let settings = denying_model(dir.path(), &fixture.url()).settings.clone();
        // The plugin path builds its caller from the settings alone, which is why it
        // was the one consumer that never consulted the owner's policy at all.
        let mut config = crate::ui::agent_panel::config_from_entry(&http_entry(&fixture.url()))
            .expect("a usable configuration");
        config = config.with_proxy(settings.proxy.clone());
        let caller = crate::model::plugins::ServerCaller::new(config);
        let error = crate::model::plugins::McpCaller::call(&caller, "echo", json!({}))
            .expect_err("a denied endpoint must refuse the call");
        let message = error.to_string();
        assert!(
            message.contains("deny") || message.contains("egress"),
            "{message}"
        );
        assert_eq!(
            fixture.connections(),
            0,
            "a denied plugin call reached the endpoint"
        );
    }

    #[test]
    fn the_security_page_can_see_and_revoke_the_exchange_grant() {
        let fixture = McpFixture::start();
        let dir = tempfile::tempdir().unwrap();
        let model = allowing_model(dir.path(), &fixture.url());
        let session = model
            .mcp_connector()
            .connect("fixture")
            .expect("the fixture answers");
        drop(session);

        // One authority: the broker the connector used is the one the application
        // exposes, and the grant it registered is enumerable and revocable.
        let broker = model.egress_broker();
        let grants = broker.grants();
        let grant = grants
            .iter()
            .find(|grant| grant.id.starts_with("app-mcp:"))
            .expect("the endpoint grant is visible on the security page");
        assert!(
            grant
                .operations
                .contains(&rc_network::egress::WebOperation::Mcp),
            "{grant:?}"
        );
        assert!(!grant.revoked);
        assert!(broker.revoke(&grant.id));

        // Revocation is sticky: the next connection must not re-mint the grant the
        // owner just revoked, and it must open no socket.
        let before = fixture.connections();
        let Err(error) = model.mcp_connector().connect("fixture") else {
            panic!("a revoked grant must refuse the next exchange");
        };
        assert!(error.contains("egress.deny.grant_revoked"), "{error}");
        assert_eq!(
            fixture.connections(),
            before,
            "a revoked grant still opened a socket"
        );
        assert!(
            model
                .egress_broker()
                .grants()
                .iter()
                .any(|grant| grant.id == "app-mcp:".to_string() + &grant_suffix(&broker)),
            "the revoked grant stays visible"
        );
    }

    /// The origin the fixture is on, for comparing grant ids without rebuilding one.
    fn grant_suffix(broker: &std::sync::Arc<rc_network::egress::EgressBroker>) -> String {
        broker
            .grants()
            .iter()
            .find(|grant| grant.id.starts_with("app-mcp:"))
            .map(|grant| grant.id.trim_start_matches("app-mcp:").to_string())
            .unwrap_or_default()
    }

    #[test]
    fn every_mcp_http_exchange_is_recorded_in_the_application_audit_trail() {
        let fixture = McpFixture::start();
        let dir = tempfile::tempdir().unwrap();
        let model = allowing_model(dir.path(), &fixture.url());
        let session = model
            .mcp_connector()
            .connect("fixture")
            .expect("the fixture answers");
        assert_eq!(session.tools().unwrap().len(), 1);
        assert!(
            !mcp_events(dir.path()).is_empty(),
            "the application audit trail has no mcp.http event: {:?}",
            AuditLog::new(dir.path().join("audit.log"), false).read()
        );
        assert!(
            stray_egress_logs(dir.path()).is_empty(),
            "a second accounting trail was created: {:?}",
            stray_egress_logs(dir.path())
        );
    }
}
