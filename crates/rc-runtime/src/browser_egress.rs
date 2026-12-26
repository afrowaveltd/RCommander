//! AB.2 — the real network boundary for the Agent Browser.
//!
//! Chrome is launched with a loopback enforcing HTTP proxy. Every browser
//! connection (navigation, subresource, worker, popup, WebSocket or tunnel) is
//! authorized through the shared [`EgressBroker`] before any upstream socket is
//! opened. The physical hop after authorization still follows the owner's
//! configured route: direct, system, environment or manual (user/enterprise)
//! proxy. A successful proxy hop is never evidence of authorization.

use crate::agent_browser::{BrowserError, now_ms};
use crate::agent_inbox::AskRequest;
use rc_core::network::ProxySettings;
use rc_core::workload::{InboxExpected, InboxRequestKind};
use rc_network::egress::{
    CallerSession, EgressAccess, EgressBroker, EgressDenial, EgressGrant, EgressRequest,
    GrantError, LogicalDestination, Scheme, WebOperation,
};
use rc_network::http::Target;
use rc_network::proxy::{self, Environment, Route};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const MAX_HEAD_BYTES: usize = 64 * 1024;
const MAX_ACTIVE_CONNECTIONS: usize = 128;
const POLL_TIMEOUT: Duration = Duration::from_millis(80);
const CONNECT_HEAD_DEADLINE: Duration = Duration::from_secs(15);

/// Configuration for the local enforcing browser egress proxy.
#[derive(Clone)]
pub struct BrowserEgressConfig {
    /// Physical route owner configuration: direct, system, environment or manual.
    pub proxy: ProxySettings,
    /// Fixed environment for isolated fixtures; `None` reads the process environment.
    pub environment: Option<Environment>,
    /// Maximum lifetime of one authorized browser exchange before the grant deadline.
    pub request_timeout: Duration,
    /// TCP connect timeout for the destination or configured upstream proxy.
    pub connect_timeout: Duration,
    /// Per-exchange response byte ceiling reserved through the broker.
    pub max_response_bytes: u64,
    /// Per-exchange request byte ceiling reserved through the broker.
    pub max_request_bytes: usize,
}

impl Default for BrowserEgressConfig {
    fn default() -> Self {
        Self {
            proxy: ProxySettings::System,
            environment: None,
            request_timeout: Duration::from_secs(60),
            connect_timeout: Duration::from_secs(8),
            max_response_bytes: 4 * 1024 * 1024,
            max_request_bytes: 1024 * 1024,
        }
    }
}

/// Understandable information about a network operation the browser gateway
/// stopped. It is attached to observations and returned by denied steps so an
/// agent can explain the stop and ask the owner for restoration through Inbox.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserNetworkDenial {
    pub destination: String,
    pub operation: String,
    pub code: String,
    pub message: String,
    pub remedy_key: String,
    pub remedy_message: String,
    pub at_ms: u64,
}

impl BrowserNetworkDenial {
    pub fn from_egress(denial: &EgressDenial) -> Self {
        let remedy = denial.remedy();
        Self {
            destination: denial.destination.clone(),
            operation: denial.operation.to_string(),
            code: denial.code().to_string(),
            message: denial.reason.to_string(),
            remedy_key: remedy.key().to_string(),
            remedy_message: remedy.message(),
            at_ms: now_ms(),
        }
    }

    fn transport(code: &str, message: &str, destination: &str) -> Self {
        Self {
            destination: destination.to_string(),
            operation: WebOperation::Fetch.name().to_string(),
            code: code.to_string(),
            message: message.to_string(),
            remedy_key: "remedy.fix_proxy".to_string(),
            remedy_message: "Check the proxy configuration or retry the request.".to_string(),
            at_ms: now_ms(),
        }
    }

    /// A complete sentence an agent can pass on to the owner.
    pub fn explanation(&self) -> String {
        format!(
            "Network operation to {} was stopped ({}): {}. Next step: {}",
            self.destination, self.code, self.message, self.remedy_message
        )
    }

    /// True when an approval for a bounded grant would restore the operation.
    pub fn can_request_restore(&self) -> bool {
        self.remedy_key == "remedy.request_grant"
    }
}

/// Build the durable Inbox request an agent uses to ask the owner to restore a
/// revoked or missing browser egress grant. Approval is validated by
/// `AgentInbox`; the broker grant is only changed by the caller after the
/// owner's explicit answer.
#[allow(clippy::too_many_arguments)]
pub fn network_restoration_request(
    denial: &BrowserNetworkDenial,
    grant_id: &str,
    owner: &str,
    workload_id: &str,
    agent_id: &str,
    project_id: &str,
    conversation_id: &str,
    task_id: &str,
    checkpoint: &str,
    task_revision: u64,
    scope_digest: &str,
) -> AskRequest {
    AskRequest {
        owner: owner.to_string(),
        workload_id: workload_id.to_string(),
        agent_id: agent_id.to_string(),
        project_id: project_id.to_string(),
        conversation_id: conversation_id.to_string(),
        task_id: task_id.to_string(),
        checkpoint: checkpoint.to_string(),
        task_revision,
        scope_digest: scope_digest.to_string(),
        kind: InboxRequestKind::Access,
        prompt: format!(
            "Allow the agent to restore network access to {}?",
            denial.destination
        ),
        description: format!(
            "{}. Approval restores the bounded browser egress grant “{grant_id}”; refusing keeps network access stopped.",
            denial.explanation()
        ),
        expected: InboxExpected::Confirmation,
        options: Vec::new(),
        permission_scope: vec![
            format!("network.fetch {grant_id}"),
            denial.destination.clone(),
        ],
        priority: 5,
        expires_at: None,
        dedupe_key: format!("browser-network-restore:{grant_id}:{}", denial.destination),
    }
}

/// Apply an owner-approved restoration for one bounded browser grant. The
/// replacement keeps consumption counters and increments the grant revision.
pub fn restore_browser_egress_grant(
    broker: &EgressBroker,
    grant: EgressGrant,
) -> Result<(), GrantError> {
    broker.replace_grant(grant)
}

#[derive(Default)]
struct GatewayState {
    allowed: AtomicU32,
    denied: AtomicU32,
    pending: Mutex<VecDeque<BrowserNetworkDenial>>,
    last: Mutex<Option<BrowserNetworkDenial>>,
}

impl GatewayState {
    fn record_allowed(&self) {
        self.allowed.fetch_add(1, Ordering::AcqRel);
    }

    fn record_denial(&self, denial: &EgressDenial) {
        self.record_notice(BrowserNetworkDenial::from_egress(denial));
    }

    fn record_failure(&self, code: &str, message: &str, destination: &str) {
        self.record_notice(BrowserNetworkDenial::transport(code, message, destination));
    }

    fn record_notice(&self, notice: BrowserNetworkDenial) {
        self.denied.fetch_add(1, Ordering::AcqRel);
        let mut last = self
            .last
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *last = Some(notice.clone());
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while pending.len() >= 32 {
            pending.pop_front();
        }
        pending.push_back(notice);
    }

    fn take_pending(&self) -> Option<BrowserNetworkDenial> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()
    }

    fn take_all_pending(&self) -> Vec<BrowserNetworkDenial> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain(..)
            .collect()
    }

    fn last(&self) -> Option<BrowserNetworkDenial> {
        self.last
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn clear(&self) {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        *self
            .last
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }
}

/// Local loopback HTTP proxy whose every exchange is authorized through
/// [`EgressBroker`]. Chrome uses it as its only proxy; the gateway then follows
/// the configured physical route (direct or system/environment/manual proxy).
pub struct BrowserEgressGateway {
    port: u16,
    state: Arc<GatewayState>,
    stop: Arc<AtomicBool>,
    listener: Option<JoinHandle<()>>,
    active: Arc<AtomicUsize>,
}

impl BrowserEgressGateway {
    pub fn start(
        broker: Arc<EgressBroker>,
        session: CallerSession,
        config: BrowserEgressConfig,
    ) -> Result<Self, BrowserError> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|_| BrowserError::BackendUnavailable("browser egress bind".into()))?;
        listener
            .set_nonblocking(true)
            .map_err(|_| BrowserError::BackendUnavailable("browser egress listener".into()))?;
        let port = listener
            .local_addr()
            .map_err(|_| BrowserError::BackendUnavailable("browser egress address".into()))?
            .port();
        let state = Arc::new(GatewayState::default());
        let stop = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicUsize::new(0));
        let thread_state = Arc::clone(&state);
        let thread_stop = Arc::clone(&stop);
        let thread_active = Arc::clone(&active);
        let thread_broker = Arc::clone(&broker);
        let thread_session = session.clone();
        let thread_config = config.clone();
        let listener_thread = thread::spawn(move || {
            while !thread_stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if thread_active.load(Ordering::Acquire) >= MAX_ACTIVE_CONNECTIONS {
                            let _ = stream.shutdown(Shutdown::Both);
                            continue;
                        }
                        let broker = Arc::clone(&thread_broker);
                        let session = thread_session.clone();
                        let config = thread_config.clone();
                        let state = Arc::clone(&thread_state);
                        let stop = Arc::clone(&thread_stop);
                        let active = Arc::clone(&thread_active);
                        active.fetch_add(1, Ordering::AcqRel);
                        thread::spawn(move || {
                            struct ActiveGuard(Arc<AtomicUsize>);
                            impl Drop for ActiveGuard {
                                fn drop(&mut self) {
                                    self.0.fetch_sub(1, Ordering::AcqRel);
                                }
                            }
                            let _guard = ActiveGuard(active);
                            serve_connection(stream, broker, session, config, state, stop);
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            port,
            state,
            stop,
            listener: Some(listener_thread),
            active,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn proxy_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn allowed_count(&self) -> u32 {
        self.state.allowed.load(Ordering::Acquire)
    }

    pub fn denied_count(&self) -> u32 {
        self.state.denied.load(Ordering::Acquire)
    }

    /// Most recent stop notice, if any.
    pub fn last_denial(&self) -> Option<BrowserNetworkDenial> {
        self.state.last()
    }

    /// Take the oldest unconsumed stop notice (fixtures and tests).
    pub fn take_pending_denial(&self) -> Option<BrowserNetworkDenial> {
        self.state.take_pending()
    }

    /// Drain every unconsumed stop notice for one browser observation.
    pub fn take_pending_denials(&self) -> Vec<BrowserNetworkDenial> {
        self.state.take_all_pending()
    }

    /// Discard pending and historical stop notices after access is restored.
    pub fn clear_denial_history(&self) {
        self.state.clear();
    }

    pub fn active_connections(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.active.load(Ordering::Acquire) > 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for BrowserEgressGateway {
    fn drop(&mut self) {
        self.stop();
    }
}

struct ParsedHead {
    method: String,
    target: String,
    version: String,
    headers: Vec<(String, String)>,
}

impl ParsedHead {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?;
        let mut lines = text.split("\r\n");
        let request_line = lines.next()?;
        let mut parts = request_line.split_whitespace();
        let method = parts.next()?.to_ascii_uppercase();
        let target = parts.next()?.to_string();
        let version = parts.next()?.to_string();
        if parts.next().is_some() || !version.starts_with("HTTP/1.") {
            return None;
        }
        if method.is_empty()
            || method.len() > 16
            || !method.bytes().all(|byte| byte.is_ascii_uppercase())
        {
            return None;
        }
        let mut headers = Vec::new();
        for line in lines {
            if line.is_empty() {
                break;
            }
            if line.starts_with([' ', '\t']) {
                return None;
            }
            let (name, value) = line.split_once(':')?;
            if name.is_empty()
                || name.len() > 128
                || value.len() > 16 * 1024
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
                || value
                    .chars()
                    .any(|character| matches!(character, '\r' | '\n' | '\0'))
            {
                return None;
            }
            headers.push((name.to_string(), value.trim().to_string()));
        }
        Some(Self {
            method,
            target,
            version,
            headers,
        })
    }

    fn header(&self, wanted: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(wanted))
            .map(|(_, value)| value.as_str())
    }
}

struct ResponseHeadInfo {
    status: u16,
    content_length: Option<u64>,
    chunked: bool,
}

impl ResponseHeadInfo {
    fn parse(bytes: &[u8], method: &str) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?;
        let mut lines = text.split("\r\n");
        let status_line = lines.next()?;
        let mut parts = status_line.split_whitespace();
        let version = parts.next()?;
        if !version.starts_with("HTTP/1.") {
            return None;
        }
        let status: u16 = parts.next()?.parse().ok()?;
        let mut content_length = None;
        let mut chunked = false;
        for line in lines {
            if line.is_empty() {
                break;
            }
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            if name.eq_ignore_ascii_case("content-length") {
                content_length = Some(value.trim().parse::<u64>().ok()?);
            } else if name.eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
        }
        let no_body = method.eq_ignore_ascii_case("HEAD")
            || (100..200).contains(&status)
            || status == 204
            || status == 304;
        if no_body {
            content_length = Some(0);
            chunked = false;
        }
        Some(Self {
            status,
            content_length,
            chunked,
        })
    }
}

#[derive(Clone)]
struct RelayControl {
    broker: Arc<EgressBroker>,
    session: CallerSession,
    access: EgressAccess,
    state: Arc<GatewayState>,
    stop: Arc<AtomicBool>,
    deadline: Instant,
    denied: Arc<AtomicBool>,
}

impl RelayControl {
    fn valid(&self) -> bool {
        if self.stop.load(Ordering::Acquire) || Instant::now() >= self.deadline {
            return false;
        }
        match self.broker.recheck_access(&self.session, &self.access) {
            Ok(()) => true,
            Err(denial) => {
                if !self.denied.swap(true, Ordering::AcqRel) {
                    self.state.record_denial(&denial);
                }
                false
            }
        }
    }
}

enum RelayError {
    Stopped,
    Budget,
    Io,
}

fn serve_connection(
    client: TcpStream,
    broker: Arc<EgressBroker>,
    session: CallerSession,
    config: BrowserEgressConfig,
    state: Arc<GatewayState>,
    stop: Arc<AtomicBool>,
) {
    let _ = client.set_nodelay(true);
    let _ = client.set_read_timeout(Some(POLL_TIMEOUT));
    let _ = client.set_write_timeout(Some(Duration::from_secs(15)));
    let mut client = client;
    let head = match read_head_until(&mut client, &stop, CONNECT_HEAD_DEADLINE) {
        Ok(head) => head,
        Err(()) => return,
    };
    let Some(parsed) = ParsedHead::parse(&head) else {
        let _ = send_http_error(
            &mut client,
            400,
            "Bad Request",
            "The Agent Browser egress proxy could not parse the request.",
        );
        return;
    };
    if parsed.method == "CONNECT" {
        serve_connect(client, &parsed, broker, session, config, state, stop);
    } else {
        serve_http(client, &parsed, broker, session, config, state, stop);
    }
}

fn connect_destination(authority: &str) -> Option<LogicalDestination> {
    if authority.is_empty()
        || authority.contains(['/', '?', '#', '@'])
        || authority
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return None;
    }
    let url = format!("https://{authority}/");
    let key = rc_core::network::OriginKey::parse(&url)?;
    let host = if key.host.contains(':') {
        format!("[{}]", key.host)
    } else {
        key.host
    };
    LogicalDestination::parse(&format!("https://{host}:{}/", key.port)).ok()
}

fn target_for_destination(destination: &LogicalDestination) -> Result<Target, String> {
    Target::parse(&format!(
        "{}://{}",
        destination.scheme().as_str(),
        destination.origin_authority()
    ))
    .map_err(|error| error.to_string())
}

fn resolve_route(config: &BrowserEgressConfig, target: &Target) -> Result<Route, String> {
    let current;
    let environment = if let Some(value) = &config.environment {
        value
    } else if target.is_loopback() {
        current = Environment::default();
        &current
    } else {
        current = Environment::current().map_err(|error| format!("proxy environment: {error}"))?;
        &current
    };
    #[cfg(test)]
    let route = proxy::resolve_with_report(
        &config.proxy,
        environment,
        target,
        target.is_loopback(),
        &proxy::SystemProxyReport::none(),
    );
    #[cfg(not(test))]
    let route = proxy::resolve(&config.proxy, environment, target, target.is_loopback());
    route.map_err(|error| format!("proxy route: {error}"))
}

fn connect_any(
    addresses: &[IpAddr],
    port: u16,
    timeout: Duration,
    stop: &AtomicBool,
) -> Result<TcpStream, ()> {
    let deadline = Instant::now() + timeout;
    for address in addresses {
        if stop.load(Ordering::Acquire) {
            return Err(());
        }
        let wait = deadline.saturating_duration_since(Instant::now());
        if wait.is_zero() {
            break;
        }
        if let Ok(stream) = TcpStream::connect_timeout(&SocketAddr::new(*address, port), wait) {
            let _ = stream.set_read_timeout(Some(POLL_TIMEOUT));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
            return Ok(stream);
        }
    }
    Err(())
}

fn connect_endpoint(
    endpoint: &rc_core::network::ProxyEndpoint,
    timeout: Duration,
    stop: &AtomicBool,
) -> Result<TcpStream, ()> {
    let addresses: Vec<SocketAddr> = if let Ok(address) = endpoint.host().parse::<IpAddr>() {
        vec![SocketAddr::new(address, endpoint.port())]
    } else {
        (endpoint.host(), endpoint.port())
            .to_socket_addrs()
            .map_err(|_| ())?
            .take(8)
            .collect()
    };
    let deadline = Instant::now() + timeout;
    for address in addresses {
        if stop.load(Ordering::Acquire) {
            return Err(());
        }
        let wait = deadline.saturating_duration_since(Instant::now());
        if wait.is_zero() {
            break;
        }
        if let Ok(stream) = TcpStream::connect_timeout(&address, wait) {
            let _ = stream.set_read_timeout(Some(POLL_TIMEOUT));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
            return Ok(stream);
        }
    }
    Err(())
}

fn serve_connect(
    mut client: TcpStream,
    parsed: &ParsedHead,
    broker: Arc<EgressBroker>,
    session: CallerSession,
    config: BrowserEgressConfig,
    state: Arc<GatewayState>,
    stop: Arc<AtomicBool>,
) {
    let Some(destination) = connect_destination(&parsed.target) else {
        let _ = send_http_error(
            &mut client,
            400,
            "Bad Request",
            "Invalid CONNECT authority.",
        );
        return;
    };
    let request = EgressRequest::for_destination(WebOperation::Fetch, destination.clone())
        .with_timeout(config.request_timeout)
        .with_response_limit(config.max_response_bytes)
        .with_request_limit(config.max_request_bytes)
        .with_purpose("browser tunnel through Agent Browser egress proxy");
    let authorized = match broker.authorize(&session, request) {
        Ok(authorized) => authorized,
        Err(denial) => {
            state.record_denial(&denial);
            let notice = BrowserNetworkDenial::from_egress(&denial);
            let _ = send_http_error(&mut client, 403, "Forbidden", &notice.explanation());
            return;
        }
    };
    state.record_allowed();
    let access = authorized.access();
    let budget = authorized.budget();
    let addresses = authorized.addresses().to_vec();
    let target = match target_for_destination(&destination) {
        Ok(target) => target,
        Err(message) => {
            state.record_failure("destination.invalid", &message, &destination.origin());
            let _ = authorized.finish_relay(None, 0, 0);
            let _ = send_http_error(&mut client, 502, "Bad Gateway", &message);
            return;
        }
    };
    let route = match resolve_route(&config, &target) {
        Ok(route) => route,
        Err(message) => {
            state.record_failure("http.proxy_configuration", &message, &destination.origin());
            let _ = authorized.finish_relay(None, 0, 0);
            let _ = send_http_error(&mut client, 502, "Bad Gateway", &message);
            return;
        }
    };
    let control = RelayControl {
        broker,
        session,
        access,
        state: Arc::clone(&state),
        stop: Arc::clone(&stop),
        deadline: Instant::now() + budget.timeout,
        denied: Arc::new(AtomicBool::new(false)),
    };
    let upstream = match route {
        Route::Direct => {
            match connect_any(
                &addresses,
                destination.port(),
                config.connect_timeout,
                &stop,
            ) {
                Ok(stream) => stream,
                Err(()) => {
                    state.record_failure(
                        "http.connection",
                        "cannot reach the approved destination",
                        &destination.origin(),
                    );
                    let _ = authorized.finish_relay(None, 0, 0);
                    let _ = send_http_error(
                        &mut client,
                        502,
                        "Bad Gateway",
                        "Cannot reach the approved destination.",
                    );
                    return;
                }
            }
        }
        Route::Http { endpoint, .. } => {
            let mut upstream = match connect_endpoint(&endpoint, config.connect_timeout, &stop) {
                Ok(stream) => stream,
                Err(()) => {
                    state.record_failure(
                        "http.proxy_connection",
                        "could not connect to the configured HTTP proxy",
                        &destination.origin(),
                    );
                    let _ = authorized.finish_relay(None, 0, 0);
                    let _ = send_http_error(
                        &mut client,
                        502,
                        "Bad Gateway",
                        "Could not connect to the configured HTTP proxy.",
                    );
                    return;
                }
            };
            let pinned = addresses.first().copied().map_or_else(
                || destination.origin_authority(),
                |address| SocketAddr::new(address, destination.port()).to_string(),
            );
            let tunnel_request = format!(
                "CONNECT {pinned} HTTP/1.1\r\nHost: {pinned}\r\nProxy-Connection: keep-alive\r\n\r\n"
            );
            if upstream.write_all(tunnel_request.as_bytes()).is_err() {
                let _ = authorized.finish_relay(None, 0, 0);
                return;
            }
            let response = match read_head_polled(&control, &mut upstream) {
                Ok(head) => head,
                Err(_) => {
                    let _ = authorized.finish_relay(None, 0, 0);
                    return;
                }
            };
            let Some(status) = parse_status_code(&response) else {
                state.record_failure(
                    "http.proxy_connection",
                    "the configured HTTP proxy returned an invalid tunnel response",
                    &destination.origin(),
                );
                let _ = authorized.finish_relay(None, 0, 0);
                let _ = send_http_error(
                    &mut client,
                    502,
                    "Bad Gateway",
                    "Invalid proxy tunnel response.",
                );
                return;
            };
            if !(200..300).contains(&status) {
                state.record_failure(
                    if status == 407 {
                        "http.proxy_authentication"
                    } else {
                        "http.proxy_connection"
                    },
                    &format!("the configured HTTP proxy refused the tunnel with HTTP {status}"),
                    &destination.origin(),
                );
                let _ = authorized.finish_relay(None, 0, 0);
                let _ = send_http_error(
                    &mut client,
                    502,
                    "Bad Gateway",
                    &format!("The configured HTTP proxy refused the tunnel (HTTP {status})."),
                );
                return;
            }
            upstream
        }
    };
    if client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .is_err()
    {
        let _ = authorized.finish_relay(None, 0, 0);
        return;
    }
    let (request_bytes, response_bytes, budget_exceeded) = relay_tunnel(
        client,
        upstream,
        &control,
        budget.request_bytes as u64,
        budget.response_bytes as u64,
    );
    if budget_exceeded {
        state.record_failure(
            "egress.deny.limit",
            "the relayed tunnel exceeded its authorized budget",
            &destination.origin(),
        );
    }
    let _ = authorized.finish_relay(None, response_bytes, request_bytes);
}

fn serve_http(
    mut client: TcpStream,
    parsed: &ParsedHead,
    broker: Arc<EgressBroker>,
    session: CallerSession,
    config: BrowserEgressConfig,
    state: Arc<GatewayState>,
    stop: Arc<AtomicBool>,
) {
    let destination = match LogicalDestination::parse(&parsed.target) {
        Ok(destination) if destination.scheme() == Scheme::Http => destination,
        _ => {
            let _ = send_http_error(
                &mut client,
                400,
                "Bad Request",
                "The egress proxy expects an absolute http:// URL or CONNECT.",
            );
            return;
        }
    };
    let request = EgressRequest::for_destination(WebOperation::Fetch, destination.clone())
        .with_timeout(config.request_timeout)
        .with_response_limit(config.max_response_bytes)
        .with_request_limit(config.max_request_bytes)
        .with_purpose("browser request through Agent Browser egress proxy");
    let authorized = match broker.authorize(&session, request) {
        Ok(authorized) => authorized,
        Err(denial) => {
            state.record_denial(&denial);
            let notice = BrowserNetworkDenial::from_egress(&denial);
            let _ = send_http_error(&mut client, 403, "Forbidden", &notice.explanation());
            return;
        }
    };
    state.record_allowed();
    let access = authorized.access();
    let budget = authorized.budget();
    let addresses = authorized.addresses().to_vec();
    let target = match target_for_destination(&destination) {
        Ok(target) => target,
        Err(message) => {
            state.record_failure("destination.invalid", &message, &destination.origin());
            let _ = authorized.finish_relay(None, 0, 0);
            let _ = send_http_error(&mut client, 502, "Bad Gateway", &message);
            return;
        }
    };
    let route = match resolve_route(&config, &target) {
        Ok(route) => route,
        Err(message) => {
            state.record_failure("http.proxy_configuration", &message, &destination.origin());
            let _ = authorized.finish_relay(None, 0, 0);
            let _ = send_http_error(&mut client, 502, "Bad Gateway", &message);
            return;
        }
    };
    let control = RelayControl {
        broker,
        session,
        access,
        state: Arc::clone(&state),
        stop: Arc::clone(&stop),
        deadline: Instant::now() + budget.timeout,
        denied: Arc::new(AtomicBool::new(false)),
    };
    let via_proxy = matches!(route, Route::Http { .. });
    let head_text = build_request_head(parsed, &destination, via_proxy);
    let head_bytes = head_text.len() as u64;
    let body_length = match parsed.header("content-length") {
        Some(value) => match value.trim().parse::<u64>() {
            Ok(length) => length,
            Err(_) => {
                let _ = authorized.finish_relay(None, 0, 0);
                let _ = send_http_error(&mut client, 400, "Bad Request", "Invalid Content-Length.");
                return;
            }
        },
        None => 0,
    };
    if parsed
        .header("transfer-encoding")
        .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"))
    {
        let _ = authorized.finish_relay(None, 0, 0);
        let _ = send_http_error(
            &mut client,
            501,
            "Not Implemented",
            "Chunked request uploads are not supported by the browser egress proxy.",
        );
        return;
    }
    if head_bytes.saturating_add(body_length) > budget.request_bytes as u64 {
        state.record_failure(
            "egress.deny.limit",
            "the browser request exceeds its authorized request budget",
            &destination.origin(),
        );
        let _ = authorized.finish_relay(None, 0, 0);
        let _ = send_http_error(
            &mut client,
            413,
            "Payload Too Large",
            "The request exceeds the authorized budget.",
        );
        return;
    }
    let mut upstream = match route {
        Route::Direct => {
            match connect_any(
                &addresses,
                destination.port(),
                config.connect_timeout,
                &stop,
            ) {
                Ok(stream) => stream,
                Err(()) => {
                    state.record_failure(
                        "http.connection",
                        "cannot reach the approved destination",
                        &destination.origin(),
                    );
                    let _ = authorized.finish_relay(None, 0, 0);
                    let _ = send_http_error(
                        &mut client,
                        502,
                        "Bad Gateway",
                        "Cannot reach the approved destination.",
                    );
                    return;
                }
            }
        }
        Route::Http { endpoint, .. } => {
            match connect_endpoint(&endpoint, config.connect_timeout, &stop) {
                Ok(stream) => stream,
                Err(()) => {
                    state.record_failure(
                        "http.proxy_connection",
                        "could not connect to the configured HTTP proxy",
                        &destination.origin(),
                    );
                    let _ = authorized.finish_relay(None, 0, 0);
                    let _ = send_http_error(
                        &mut client,
                        502,
                        "Bad Gateway",
                        "Could not connect to the configured HTTP proxy.",
                    );
                    return;
                }
            }
        }
    };
    if upstream.write_all(head_text.as_bytes()).is_err() {
        let _ = authorized.finish_relay(None, head_bytes, 0);
        return;
    }
    let mut request_bytes = head_bytes;
    if body_length > 0 {
        let mut copied = 0u64;
        let outcome = copy_exact(
            &control,
            &mut client,
            &mut upstream,
            body_length,
            &mut copied,
            (budget.request_bytes as u64).saturating_sub(head_bytes),
        );
        request_bytes = request_bytes.saturating_add(copied);
        if !matches!(outcome, Ok(())) {
            let _ = authorized.finish_relay(None, 0, request_bytes);
            return;
        }
    }
    let response_head = match read_head_polled(&control, &mut upstream) {
        Ok(head) => head,
        Err(error) => {
            if matches!(error, RelayError::Budget) {
                state.record_failure(
                    "egress.deny.limit",
                    "the browser response exceeded its authorized budget",
                    &destination.origin(),
                );
            }
            let _ = authorized.finish_relay(None, 0, request_bytes);
            return;
        }
    };
    let Some(info) = ResponseHeadInfo::parse(&response_head, &parsed.method) else {
        let _ = authorized.finish_relay(None, 0, request_bytes);
        let _ = send_http_error(
            &mut client,
            502,
            "Bad Gateway",
            "The destination returned an invalid HTTP response.",
        );
        return;
    };
    if info.status == 407 {
        state.record_failure(
            "http.proxy_authentication",
            "the configured HTTP proxy requires authentication",
            &destination.origin(),
        );
    }
    let head_len = response_head.len() as u64;
    if client.write_all(&response_head).is_err() {
        let _ = authorized.finish_relay(Some(info.status), head_len, request_bytes);
        return;
    }
    let mut response_bytes = head_len;
    if info.status == 101 {
        let (extra_request, extra_response, budget_exceeded) = relay_tunnel(
            client,
            upstream,
            &control,
            (budget.request_bytes as u64).saturating_sub(request_bytes),
            (budget.response_bytes as u64).saturating_sub(response_bytes),
        );
        if budget_exceeded {
            state.record_failure(
                "egress.deny.limit",
                "the upgraded browser connection exceeded its authorized budget",
                &destination.origin(),
            );
        }
        let _ = authorized.finish_relay(
            Some(info.status),
            response_bytes.saturating_add(extra_response),
            request_bytes.saturating_add(extra_request),
        );
        return;
    }
    let limit = budget.response_bytes as u64;
    let body_result = if info.chunked {
        let mut copied = 0u64;
        copy_chunked(
            &control,
            &mut upstream,
            &mut client,
            &mut copied,
            limit.saturating_sub(response_bytes),
        )
        .map(|()| {
            response_bytes = response_bytes.saturating_add(copied);
        })
    } else if let Some(length) = info.content_length {
        let mut copied = 0u64;
        copy_exact(
            &control,
            &mut upstream,
            &mut client,
            length,
            &mut copied,
            limit.saturating_sub(response_bytes),
        )
        .map(|()| {
            response_bytes = response_bytes.saturating_add(copied);
        })
    } else {
        let mut copied = 0u64;
        copy_to_eof(
            &control,
            &mut upstream,
            &mut client,
            &mut copied,
            limit.saturating_sub(response_bytes),
        )
        .map(|()| {
            response_bytes = response_bytes.saturating_add(copied);
        })
    };
    if matches!(body_result, Err(RelayError::Budget)) {
        state.record_failure(
            "egress.deny.limit",
            "the browser response exceeded its authorized budget",
            &destination.origin(),
        );
    }
    let _ = authorized.finish_relay(Some(info.status), response_bytes, request_bytes);
    let _ = client.shutdown(Shutdown::Both);
    let _ = upstream.shutdown(Shutdown::Both);
}

fn build_request_head(
    parsed: &ParsedHead,
    destination: &LogicalDestination,
    via_proxy: bool,
) -> String {
    let target = if via_proxy {
        destination.normalized()
    } else {
        destination.request_target()
    };
    let upgrade = parsed.headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("upgrade") && value.eq_ignore_ascii_case("websocket")
    });
    let mut out = format!("{} {target} {}\r\n", parsed.method, parsed.version);
    out.push_str(&format!("Host: {}\r\n", destination.origin_authority()));
    for (name, value) in &parsed.headers {
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host"
                | "proxy-connection"
                | "proxy-authorization"
                | "proxy-authenticate"
                | "connection"
                | "keep-alive"
                | "upgrade"
        ) {
            continue;
        }
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    if upgrade {
        out.push_str("Connection: Upgrade\r\nUpgrade: websocket\r\n");
    } else {
        out.push_str("Connection: close\r\n");
    }
    out.push_str("\r\n");
    out
}

fn parse_status_code(head: &[u8]) -> Option<u16> {
    let text = std::str::from_utf8(head).ok()?;
    text.lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse::<u16>()
        .ok()
}

fn send_http_error(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    message: &str,
) -> std::io::Result<()> {
    let body = format!("{message}\n");
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

fn read_head_until(
    stream: &mut TcpStream,
    stop: &AtomicBool,
    timeout: Duration,
) -> Result<Vec<u8>, ()> {
    let deadline = Instant::now() + timeout;
    let mut out = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    loop {
        if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
            return Err(());
        }
        if out.len() >= MAX_HEAD_BYTES {
            return Err(());
        }
        match stream.read(&mut byte) {
            Ok(0) => return Err(()),
            Ok(_) => {
                out.push(byte[0]);
                if out.len() >= 4 && &out[out.len() - 4..] == b"\r\n\r\n" {
                    return Ok(out);
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(_) => return Err(()),
        }
    }
}

fn read_head_polled(control: &RelayControl, stream: &mut TcpStream) -> Result<Vec<u8>, RelayError> {
    let mut out = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    loop {
        if !control.valid() {
            return Err(RelayError::Stopped);
        }
        if out.len() >= MAX_HEAD_BYTES {
            return Err(RelayError::Io);
        }
        match stream.read(&mut byte) {
            Ok(0) => return Err(RelayError::Io),
            Ok(_) => {
                out.push(byte[0]);
                if out.len() >= 4 && &out[out.len() - 4..] == b"\r\n\r\n" {
                    return Ok(out);
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(_) => return Err(RelayError::Io),
        }
    }
}

fn read_line_polled(
    control: &RelayControl,
    stream: &mut TcpStream,
    max: usize,
) -> Result<Vec<u8>, RelayError> {
    let mut line = Vec::with_capacity(64);
    let mut byte = [0u8; 1];
    loop {
        if !control.valid() {
            return Err(RelayError::Stopped);
        }
        if line.len() >= max {
            return Err(RelayError::Io);
        }
        match stream.read(&mut byte) {
            Ok(0) => return Err(RelayError::Io),
            Ok(_) => {
                line.push(byte[0]);
                if line.len() >= 2 && &line[line.len() - 2..] == b"\r\n" {
                    return Ok(line);
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(_) => return Err(RelayError::Io),
        }
    }
}

fn copy_exact(
    control: &RelayControl,
    src: &mut TcpStream,
    dst: &mut TcpStream,
    length: u64,
    copied: &mut u64,
    limit: u64,
) -> Result<(), RelayError> {
    let mut remaining = length;
    let mut buffer = [0u8; 16 * 1024];
    while remaining > 0 {
        if !control.valid() {
            return Err(RelayError::Stopped);
        }
        let want = usize::try_from(remaining.min(buffer.len() as u64)).unwrap_or(buffer.len());
        match src.read(&mut buffer[..want]) {
            Ok(0) => return Err(RelayError::Io),
            Ok(read) => {
                if *copied + read as u64 > limit {
                    return Err(RelayError::Budget);
                }
                dst.write_all(&buffer[..read]).map_err(|_| RelayError::Io)?;
                *copied += read as u64;
                remaining -= read as u64;
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(_) => return Err(RelayError::Io),
        }
    }
    Ok(())
}

fn copy_to_eof(
    control: &RelayControl,
    src: &mut TcpStream,
    dst: &mut TcpStream,
    copied: &mut u64,
    limit: u64,
) -> Result<(), RelayError> {
    let mut buffer = [0u8; 16 * 1024];
    loop {
        if !control.valid() {
            return Err(RelayError::Stopped);
        }
        match src.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => {
                if *copied + read as u64 > limit {
                    return Err(RelayError::Budget);
                }
                dst.write_all(&buffer[..read]).map_err(|_| RelayError::Io)?;
                *copied += read as u64;
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(_) => return Err(RelayError::Io),
        }
    }
}

fn copy_chunked(
    control: &RelayControl,
    src: &mut TcpStream,
    dst: &mut TcpStream,
    copied: &mut u64,
    limit: u64,
) -> Result<(), RelayError> {
    loop {
        let line = read_line_polled(control, src, 4096)?;
        if *copied + line.len() as u64 > limit {
            return Err(RelayError::Budget);
        }
        dst.write_all(&line).map_err(|_| RelayError::Io)?;
        *copied += line.len() as u64;
        let text = std::str::from_utf8(&line).map_err(|_| RelayError::Io)?;
        let size_text = text
            .trim_end()
            .split(';')
            .next()
            .ok_or(RelayError::Io)?
            .trim();
        let size = u64::from_str_radix(size_text, 16).map_err(|_| RelayError::Io)?;
        if size == 0 {
            loop {
                let trailer = read_line_polled(control, src, 8192)?;
                if *copied + trailer.len() as u64 > limit {
                    return Err(RelayError::Budget);
                }
                dst.write_all(&trailer).map_err(|_| RelayError::Io)?;
                *copied += trailer.len() as u64;
                if trailer == b"\r\n" {
                    return Ok(());
                }
            }
        }
        copy_exact(control, src, dst, size, copied, limit)?;
        let mut crlf = [0u8; 2];
        loop {
            if !control.valid() {
                return Err(RelayError::Stopped);
            }
            match src.read(&mut crlf) {
                Ok(2) => break,
                Ok(_) => return Err(RelayError::Io),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => return Err(RelayError::Io),
            }
        }
        if *copied + 2 > limit {
            return Err(RelayError::Budget);
        }
        dst.write_all(&crlf).map_err(|_| RelayError::Io)?;
        *copied += 2;
    }
}

fn relay_tunnel(
    client: TcpStream,
    upstream: TcpStream,
    control: &RelayControl,
    request_limit: u64,
    response_limit: u64,
) -> (u64, u64, bool) {
    let (Ok(client_reader), Ok(upstream_writer), Ok(upstream_reader), Ok(client_writer)) = (
        client.try_clone(),
        upstream.try_clone(),
        upstream.try_clone(),
        client.try_clone(),
    ) else {
        return (0, 0, false);
    };
    let done = Arc::new(AtomicBool::new(false));
    let control_request = control.clone();
    let control_response = control.clone();
    let done_request = Arc::clone(&done);
    let done_response = Arc::clone(&done);
    let request_thread = thread::spawn(move || {
        pump_direction(
            &control_request,
            &done_request,
            client_reader,
            upstream_writer,
            request_limit,
        )
    });
    let response_thread = thread::spawn(move || {
        pump_direction(
            &control_response,
            &done_response,
            upstream_reader,
            client_writer,
            response_limit,
        )
    });
    let (request_bytes, request_budget) = request_thread.join().unwrap_or((0, false));
    let (response_bytes, response_budget) = response_thread.join().unwrap_or((0, false));
    let _ = client.shutdown(Shutdown::Both);
    let _ = upstream.shutdown(Shutdown::Both);
    (
        request_bytes,
        response_bytes,
        request_budget || response_budget,
    )
}

fn pump_direction(
    control: &RelayControl,
    done: &AtomicBool,
    mut src: TcpStream,
    mut dst: TcpStream,
    limit: u64,
) -> (u64, bool) {
    let mut total = 0u64;
    let mut budget_exceeded = false;
    let mut buffer = [0u8; 16 * 1024];
    loop {
        if done.load(Ordering::Acquire) || !control.valid() {
            break;
        }
        match src.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                if total + read as u64 > limit {
                    budget_exceeded = true;
                    break;
                }
                if dst.write_all(&buffer[..read]).is_err() {
                    break;
                }
                total += read as u64;
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(_) => break,
        }
    }
    done.store(true, Ordering::Release);
    let _ = src.shutdown(Shutdown::Both);
    let _ = dst.shutdown(Shutdown::Both);
    (total, budget_exceeded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_browser::BrowserSessionConfig;
    use crate::agent_inbox::AgentInbox;
    use rc_core::policy::Policy;
    use rc_core::workload::Journal;
    use rc_network::dns::LookupPool;
    use rc_network::egress::{CallerScope, OriginScope, Zone};
    use std::sync::atomic::AtomicUsize;

    struct Fixture {
        port: u16,
        hits: Arc<AtomicUsize>,
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl Fixture {
        fn serve(
            counter: Arc<AtomicUsize>,
            handler: impl Fn(&str, &mut TcpStream) + Send + Sync + 'static,
        ) -> Self {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let stop = Arc::new(AtomicBool::new(false));
            let thread_stop = Arc::clone(&stop);
            let hits = Arc::clone(&counter);
            let handler = Arc::new(handler);
            let handle = thread::spawn(move || {
                while !thread_stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            hits.fetch_add(1, Ordering::AcqRel);
                            let handler = Arc::clone(&handler);
                            thread::spawn(move || {
                                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                                let mut head = Vec::new();
                                let mut byte = [0u8; 1];
                                while head.len() < 16 * 1024 {
                                    match stream.read(&mut byte) {
                                        Ok(0) | Err(_) => break,
                                        Ok(_) => {
                                            head.push(byte[0]);
                                            if head.ends_with(b"\r\n\r\n") {
                                                break;
                                            }
                                        }
                                    }
                                }
                                let text = String::from_utf8_lossy(&head);
                                handler(&text, &mut stream);
                            });
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                port,
                hits: counter,
                stop,
                handle: Some(handle),
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn broker_with_grant(
        grant: EgressGrant,
        operations: &[WebOperation],
    ) -> (Arc<EgressBroker>, CallerSession) {
        let broker = Arc::new(EgressBroker::new(
            Arc::new(Policy::for_user_profile(None)),
            Arc::new(LookupPool::new(1, 8).unwrap()),
        ));
        broker.grant(grant).unwrap();
        let caller = broker.admit(
            CallerScope::new("agent:agent-browser")
                .with_task("task-1")
                .with_role("browser")
                .allowing(operations),
        );
        (broker, caller)
    }

    fn loopback_grant(id: &str, scheme: Scheme, port: u16) -> EgressGrant {
        EgressGrant::new(id, "read a local browser fixture", &[WebOperation::Fetch])
            .origin(OriginScope::new(scheme, "127.0.0.1", port, "").unwrap())
            .zones(&[Zone::Loopback])
            .requests(256)
            .total_bytes(64 * 1024 * 1024)
    }

    fn send_raw_proxy(port: u16, request: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = Vec::new();
        let _ = stream.read_to_end(&mut response);
        String::from_utf8_lossy(&response).into_owned()
    }

    #[test]
    fn gateway_allows_granted_http_and_denies_unlisted_without_upstream_connection() {
        let hits = Arc::new(AtomicUsize::new(0));
        let fixture = Fixture::serve(Arc::clone(&hits), |request, stream| {
            assert!(request.contains("Host: 127.0.0.1:"));
            let body = "<html>allowed fixture page</html>";
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        });
        let (broker, caller) = broker_with_grant(
            loopback_grant("fixture", Scheme::Http, fixture.port),
            &[WebOperation::Fetch],
        );
        let gateway = BrowserEgressGateway::start(
            Arc::clone(&broker),
            caller,
            BrowserEgressConfig {
                proxy: ProxySettings::Direct,
                environment: Some(Environment::default()),
                ..BrowserEgressConfig::default()
            },
        )
        .unwrap();
        let response = send_raw_proxy(
            gateway.port(),
            &format!(
                "GET http://127.0.0.1:{}/page HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nProxy-Connection: keep-alive\r\n\r\n",
                fixture.port, fixture.port
            ),
        );
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        assert!(response.contains("allowed fixture page"));
        assert_eq!(hits.load(Ordering::Acquire), 1);
        assert_eq!(gateway.allowed_count(), 1);
        assert_eq!(gateway.denied_count(), 0);

        // A different origin on the same local server is refused before any
        // upstream connection is opened.
        let other = Fixture::serve(Arc::new(AtomicUsize::new(0)), |_, stream| {
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nno");
        });
        let denied = send_raw_proxy(
            gateway.port(),
            &format!(
                "GET http://127.0.0.1:{}/secret HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
                other.port, other.port
            ),
        );
        assert!(denied.starts_with("HTTP/1.1 403 Forbidden"), "{denied}");
        assert_eq!(other.hits.load(Ordering::Acquire), 0);
        let notice = gateway.take_pending_denial().unwrap();
        assert_eq!(notice.code, "egress.deny.origin");
        assert!(notice.explanation().contains("not an approved destination"));
        assert_eq!(gateway.denied_count(), 1);
    }

    #[test]
    fn gateway_uses_configured_manual_and_environment_proxy_routes() {
        let proxy_hits = Arc::new(AtomicUsize::new(0));
        let upstream_proxy = Fixture::serve(Arc::clone(&proxy_hits), |request, stream| {
            assert!(
                request.starts_with("GET http://docs.fixture.test/page HTTP/1.1"),
                "upstream proxy must receive an absolute-form request: {request}"
            );
            let body = "via corporate proxy";
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        });
        let resolver = Arc::new(
            LookupPool::scripted(1, 8, |_, _| {
                Ok(vec![SocketAddr::new(IpAddr::from([93, 184, 216, 34]), 80)])
            })
            .unwrap(),
        );
        let broker = Arc::new(EgressBroker::new(
            Arc::new(Policy::for_user_profile(None)),
            resolver,
        ));
        broker
            .grant(
                EgressGrant::new("public", "public internet", &[WebOperation::Fetch])
                    .origin(OriginScope::new(Scheme::Http, "docs.fixture.test", 80, "").unwrap())
                    .zones(&[Zone::Public])
                    .requests(8)
                    .total_bytes(64 * 1024 * 1024),
            )
            .unwrap();
        let caller =
            broker.admit(CallerScope::new("agent:agent-browser").allowing(&[WebOperation::Fetch]));
        let manual =
            ProxySettings::manual(&format!("127.0.0.1:{}", upstream_proxy.port), "").unwrap();
        for (proxy, environment) in [
            (manual, Some(Environment::default())),
            (
                ProxySettings::Environment,
                Some(Environment::new(
                    Some(format!("127.0.0.1:{}", upstream_proxy.port)),
                    None,
                    String::new(),
                )),
            ),
        ] {
            let gateway = BrowserEgressGateway::start(
                Arc::clone(&broker),
                caller.clone(),
                BrowserEgressConfig {
                    proxy,
                    environment,
                    ..BrowserEgressConfig::default()
                },
            )
            .unwrap();
            let response = send_raw_proxy(
                gateway.port(),
                "GET http://docs.fixture.test/page HTTP/1.1\r\nHost: docs.fixture.test\r\n\r\n",
            );
            assert!(response.contains("via corporate proxy"), "{response}");
        }
        assert_eq!(proxy_hits.load(Ordering::Acquire), 2);
    }

    #[test]
    fn revocation_stops_active_and_future_exchanges_and_restoration_resumes() {
        let hits = Arc::new(AtomicUsize::new(0));
        let fixture = Fixture::serve(Arc::clone(&hits), |request, stream| {
            if request.starts_with("GET /stream") {
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                );
                for index in 0..100u32 {
                    let chunk = format!("{index:08}\r\n");
                    if stream.write_all(chunk.as_bytes()).is_err() {
                        return;
                    }
                    if stream.write_all(b"data\r\n").is_err() {
                        return;
                    }
                    if stream.write_all(b"line\r\n").is_err() {
                        return;
                    }
                    thread::sleep(Duration::from_millis(40));
                }
            } else {
                let body = "restored";
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let (broker, caller) = broker_with_grant(
            loopback_grant("internet", Scheme::Http, fixture.port),
            &[WebOperation::Fetch],
        );
        let gateway = BrowserEgressGateway::start(
            Arc::clone(&broker),
            caller,
            BrowserEgressConfig {
                proxy: ProxySettings::Direct,
                environment: Some(Environment::default()),
                ..BrowserEgressConfig::default()
            },
        )
        .unwrap();
        let mut active = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        active
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            active,
            "GET http://127.0.0.1:{}/stream HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
            fixture.port, fixture.port
        )
        .unwrap();
        let mut buffer = [0u8; 4096];
        let first = active.read(&mut buffer).unwrap();
        assert!(first > 0);
        let text = String::from_utf8_lossy(&buffer[..first]);
        assert!(text.contains("200 OK"), "{text}");

        assert!(broker.revoke("internet"));
        // The active streaming exchange must be stopped promptly after revocation.
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut closed = false;
        while Instant::now() < deadline {
            match active.read(&mut buffer) {
                Ok(0) => {
                    closed = true;
                    break;
                }
                Ok(_) => continue,
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(_) => {
                    closed = true;
                    break;
                }
            }
        }
        assert!(closed, "revocation must close the active exchange");
        let notice = gateway.take_pending_denial().unwrap();
        assert_eq!(notice.code, "egress.deny.grant_revoked");
        assert!(notice.can_request_restore());

        let denied = send_raw_proxy(
            gateway.port(),
            &format!(
                "GET http://127.0.0.1:{}/after HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
                fixture.port, fixture.port
            ),
        );
        assert!(denied.starts_with("HTTP/1.1 403 Forbidden"), "{denied}");
        assert!(denied.contains("egress.deny.grant_revoked"));
        assert_eq!(
            gateway.take_pending_denial().unwrap().code,
            "egress.deny.grant_revoked"
        );

        restore_browser_egress_grant(
            &broker,
            loopback_grant("internet", Scheme::Http, fixture.port),
        )
        .unwrap();
        let restored = send_raw_proxy(
            gateway.port(),
            &format!(
                "GET http://127.0.0.1:{}/after HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
                fixture.port, fixture.port
            ),
        );
        assert!(restored.starts_with("HTTP/1.1 200 OK"), "{restored}");
        assert!(restored.contains("restored"));
    }

    #[test]
    fn connect_tunnel_is_authorized_tunnelled_and_stopped_on_revocation() {
        let echo_hits = Arc::new(AtomicUsize::new(0));
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let echo_port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop_echo = Arc::new(AtomicBool::new(false));
        let stop_echo_thread = Arc::clone(&stop_echo);
        let echo_hits_thread = Arc::clone(&echo_hits);
        let echo_handle = thread::spawn(move || {
            while !stop_echo_thread.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        echo_hits_thread.fetch_add(1, Ordering::AcqRel);
                        thread::spawn(move || {
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
                            let mut buffer = [0u8; 256];
                            loop {
                                match stream.read(&mut buffer) {
                                    Ok(0) => break,
                                    Ok(read) => {
                                        if stream.write_all(&buffer[..read]).is_err() {
                                            break;
                                        }
                                    }
                                    Err(error)
                                        if matches!(
                                            error.kind(),
                                            std::io::ErrorKind::WouldBlock
                                                | std::io::ErrorKind::TimedOut
                                                | std::io::ErrorKind::Interrupted
                                        ) => {}
                                    Err(_) => break,
                                }
                            }
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        let (broker, caller) = broker_with_grant(
            loopback_grant("tunnel", Scheme::Https, echo_port),
            &[WebOperation::Fetch],
        );
        let gateway = BrowserEgressGateway::start(
            Arc::clone(&broker),
            caller,
            BrowserEgressConfig {
                proxy: ProxySettings::Direct,
                environment: Some(Environment::default()),
                ..BrowserEgressConfig::default()
            },
        )
        .unwrap();
        let mut tunnel = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        tunnel
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            tunnel,
            "CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\nHost: 127.0.0.1:{echo_port}\r\n\r\n"
        )
        .unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            tunnel.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head);
        assert!(
            head.starts_with("HTTP/1.1 200 Connection Established"),
            "{head}"
        );
        tunnel.write_all(b"ping-through-tunnel").unwrap();
        let mut echoed = [0u8; 19];
        tunnel.read_exact(&mut echoed).unwrap();
        assert_eq!(&echoed, b"ping-through-tunnel");
        assert_eq!(echo_hits.load(Ordering::Acquire), 1);

        assert!(broker.revoke("tunnel"));
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut closed = false;
        while Instant::now() < deadline {
            match tunnel.read(&mut byte) {
                Ok(0) => {
                    closed = true;
                    break;
                }
                Ok(_) => continue,
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(_) => {
                    closed = true;
                    break;
                }
            }
        }
        assert!(closed, "revocation must close the active tunnel");
        assert_eq!(
            gateway.take_pending_denial().unwrap().code,
            "egress.deny.grant_revoked"
        );
        let refused = send_raw_proxy(
            gateway.port(),
            &format!(
                "CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\nHost: 127.0.0.1:{echo_port}\r\n\r\n"
            ),
        );
        assert!(refused.starts_with("HTTP/1.1 403 Forbidden"), "{refused}");
        assert_eq!(echo_hits.load(Ordering::Acquire), 1);

        stop_echo.store(true, Ordering::Release);
        let _ = echo_handle.join();
    }

    #[test]
    fn connect_tunnel_uses_configured_upstream_proxy_for_public_destinations() {
        let upstream_hits = Arc::new(AtomicUsize::new(0));
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let proxy_port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop_upstream = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop_upstream);
        let hits_thread = Arc::clone(&upstream_hits);
        let upstream_handle = thread::spawn(move || {
            while !stop_thread.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        hits_thread.fetch_add(1, Ordering::AcqRel);
                        thread::spawn(move || {
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
                            let mut head = Vec::new();
                            let mut byte = [0u8; 1];
                            while head.len() < 16 * 1024 {
                                match stream.read(&mut byte) {
                                    Ok(0) => return,
                                    Ok(_) => {
                                        head.push(byte[0]);
                                        if head.ends_with(b"\r\n\r\n") {
                                            break;
                                        }
                                    }
                                    Err(error)
                                        if matches!(
                                            error.kind(),
                                            std::io::ErrorKind::WouldBlock
                                                | std::io::ErrorKind::TimedOut
                                                | std::io::ErrorKind::Interrupted
                                        ) => {}
                                    Err(_) => return,
                                }
                            }
                            let text = String::from_utf8_lossy(&head);
                            assert!(
                                text.starts_with("CONNECT 93.184.216.34:443 HTTP/1.1"),
                                "upstream proxy must receive a pinned numeric CONNECT: {text}"
                            );
                            if stream
                                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                                .is_err()
                            {
                                return;
                            }
                            let mut buffer = [0u8; 256];
                            loop {
                                match stream.read(&mut buffer) {
                                    Ok(0) => break,
                                    Ok(read) => {
                                        if stream.write_all(&buffer[..read]).is_err() {
                                            break;
                                        }
                                    }
                                    Err(error)
                                        if matches!(
                                            error.kind(),
                                            std::io::ErrorKind::WouldBlock
                                                | std::io::ErrorKind::TimedOut
                                                | std::io::ErrorKind::Interrupted
                                        ) => {}
                                    Err(_) => break,
                                }
                            }
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        let resolver = Arc::new(
            LookupPool::scripted(1, 8, |_, _| {
                Ok(vec![SocketAddr::new(IpAddr::from([93, 184, 216, 34]), 443)])
            })
            .unwrap(),
        );
        let broker = Arc::new(EgressBroker::new(
            Arc::new(Policy::for_user_profile(None)),
            resolver,
        ));
        broker
            .grant(
                EgressGrant::new("public-https", "public https", &[WebOperation::Fetch])
                    .origin(
                        OriginScope::new(Scheme::Https, "public.fixture.test", 443, "").unwrap(),
                    )
                    .zones(&[Zone::Public])
                    .requests(8)
                    .total_bytes(64 * 1024 * 1024),
            )
            .unwrap();
        let caller =
            broker.admit(CallerScope::new("agent:agent-browser").allowing(&[WebOperation::Fetch]));
        let manual = ProxySettings::manual(&format!("127.0.0.1:{proxy_port}"), "").unwrap();
        let gateway = BrowserEgressGateway::start(
            Arc::clone(&broker),
            caller,
            BrowserEgressConfig {
                proxy: manual,
                environment: Some(Environment::default()),
                ..BrowserEgressConfig::default()
            },
        )
        .unwrap();
        let mut tunnel = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        tunnel
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            tunnel,
            "CONNECT public.fixture.test:443 HTTP/1.1\r\nHost: public.fixture.test:443\r\n\r\n"
        )
        .unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            tunnel.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head);
        assert!(
            head.starts_with("HTTP/1.1 200 Connection Established"),
            "{head}"
        );
        tunnel.write_all(b"tunnel-via-upstream").unwrap();
        let mut echoed = [0u8; 19];
        tunnel.read_exact(&mut echoed).unwrap();
        assert_eq!(&echoed, b"tunnel-via-upstream");
        assert_eq!(upstream_hits.load(Ordering::Acquire), 1);
        stop_upstream.store(true, Ordering::Release);
        let _ = upstream_handle.join();
    }

    #[test]
    fn restoration_request_is_a_confirmation_and_inbox_validates_owner_answer() {
        let directory = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(directory.path());
        let inbox = AgentInbox::new(journal, Arc::new(|| 1_000));
        let denial = BrowserNetworkDenial {
            destination: "https://example.com/".into(),
            operation: "web.fetch".into(),
            code: "egress.deny.grant_revoked".into(),
            message: "the approval “browser-internet” was revoked".into(),
            remedy_key: "remedy.request_grant".into(),
            remedy_message: "approve a bounded grant for this exact destination".into(),
            at_ms: 1_000,
        };
        let request = network_restoration_request(
            &denial,
            "browser-internet",
            "owner",
            "workload-1",
            "agent-browser",
            "project",
            "conversation",
            "task-1",
            "checkpoint",
            3,
            "digest",
        );
        assert_eq!(request.kind, InboxRequestKind::Access);
        assert_eq!(request.expected, InboxExpected::Confirmation);
        assert!(
            request
                .permission_scope
                .iter()
                .any(|scope| scope.contains("browser-internet"))
        );
        let outcome = inbox.ask(request).unwrap();
        assert_eq!(
            outcome.request.status,
            rc_core::workload::InboxRequestStatus::Pending
        );
        let answer = inbox
            .answer_natural(
                "owner",
                "workload-1",
                &outcome.request.id,
                "Ano, schvaluji.",
                3,
                "digest",
            )
            .unwrap();
        assert!(matches!(
            answer,
            crate::agent_inbox::InboxResolution::Answered(ref reply)
                if reply.kind == rc_core::workload::InboxAnswerKind::Approve
        ));
        // The Inbox decision is not itself a broker grant: until the caller
        // applies the reviewed grant, the broker stays closed.
        let (broker, _) = broker_with_grant(
            loopback_grant("fixture", Scheme::Http, 9),
            &[WebOperation::Fetch],
        );
        let caller =
            broker.admit(CallerScope::new("agent:agent-browser").allowing(&[WebOperation::Fetch]));
        assert!(
            broker
                .authorize(
                    &caller,
                    EgressRequest::parse(WebOperation::Fetch, "http://127.0.0.1:10/x").unwrap()
                )
                .is_err()
        );
    }

    #[test]
    fn fixture_config_must_opt_in_to_loopback_explicitly() {
        let config = BrowserSessionConfig::fixture("owner", "project", "task", "agent");
        assert!(config.allow_loopback_fixtures);
        let mut production = config.clone();
        production.allow_loopback_fixtures = false;
        let serialized = serde_json::to_string(&production).unwrap();
        assert!(serialized.contains("\"allow_loopback_fixtures\":false"));
    }
}
