//! The MCP **client**: consumes external MCP servers from the agent panel.
//!
//! A client is synchronous and blocking. It speaks JSON-RPC 2.0 over one of two
//! transports:
//!
//! * [`Transport::Stdio`] spawns a child process, talks newline-delimited
//!   JSON-RPC on its stdin/stdout and drains stderr into error messages.
//! * [`Transport::Http`] posts one JSON-RPC message per HTTP request and reads
//!   one JSON-RPC response back.
//!
//! # Documented limitations
//!
//! * **HTTP**: `http://` and, on desktop platforms, `https://` endpoints are
//!   supported; TLS verification, framing, deadlines and the proxy hop belong to
//!   `rc_network::http`. A `text/event-stream` answer is parsed as a stream of
//!   events and the client stops at its own response, so a live stream is bounded
//!   rather than discarded. Only one response per request is understood, so
//!   server-initiated sampling/elicitation cannot work.
//! * **Timeouts**: `timeout_ms` is enforced per request. The stdio transport
//!   reads on a helper thread and uses `recv_timeout`, so a silent server
//!   produces [`McpError::Timeout`] instead of hanging; the helper thread is
//!   detached and ends when the child closes its stdout.
//! * **Cancellation**: the client exposes [`McpClient::control`]; cancelling it
//!   stops the current exchange. The client does not send
//!   `notifications/cancelled`, so a server may keep working on a request whose
//!   answer will be discarded.
//! * Server-to-client traffic (notifications and requests such as
//!   `sampling/createMessage`) is ignored: while waiting for a response the
//!   client skips anything that carries a `method`, and answers nothing.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rc_network::http::{ProxySettings, StreamControl};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::PROTOCOL_VERSION;
use crate::http::HttpChannel;
use crate::jsonrpc::{self, RpcError, RpcResponse};
use crate::server::ToolDescriptor;

/// Default per-request timeout of an [`McpClient`], in milliseconds.
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;

/// How the client reaches an MCP server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Transport {
    /// Spawn a child process and speak JSON-RPC over stdin/stdout.
    Stdio {
        /// Executable to run.
        command: String,
        /// Command line arguments.
        #[serde(default)]
        args: Vec<String>,
        /// Extra environment variables for the child.
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    /// POST JSON-RPC messages to an HTTP endpoint.
    Http {
        /// Endpoint URL (`http://`, or `https://` on desktop platforms).
        url: String,
        /// Optional bearer token sent as `Authorization: Bearer …`.
        #[serde(default)]
        token: Option<String>,
    },
}

/// Configuration of an [`McpClient`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpClientConfig {
    /// Name reported to the server as `clientInfo.name`.
    pub name: String,
    /// How to reach the server.
    pub transport: Transport,
    /// Saved endpoint zone, included in the fingerprint. The host supplies the matching grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_zone: Option<String>,
    /// Per-request timeout in milliseconds.
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// Proxy route for an HTTP endpoint.
    ///
    /// Excluded from [`McpClientConfig::fingerprint`]: the proxy decides where the
    /// connection physically goes, not which server is being approved, so changing
    /// it must not silently invalidate the owner's tool approvals.
    #[serde(skip)]
    pub proxy: ProxySettings,
}

fn default_timeout_ms() -> u64 {
    DEFAULT_TIMEOUT_MS
}

impl Default for McpClientConfig {
    fn default() -> Self {
        McpClientConfig {
            name: "rcommander".to_string(),
            transport: Transport::Stdio {
                command: String::new(),
                args: Vec::new(),
                env: BTreeMap::new(),
            },
            timeout_ms: DEFAULT_TIMEOUT_MS,
            egress_zone: None,
            proxy: ProxySettings::default(),
        }
    }
}

impl McpClientConfig {
    /// Identity of the configured connection, including its transport arguments and environment.
    /// Only the digest is stored with catalogue approvals.
    pub fn fingerprint(&self) -> String {
        let mut value =
            serde_json::to_value(self).expect("client configuration serializes to JSON");
        value.sort_all_objects();
        rc_core::transaction::hash_bytes(value.to_string().as_bytes())
    }

    /// Configuration for a server started as a child process.
    pub fn stdio(name: impl Into<String>, command: impl Into<String>) -> Self {
        McpClientConfig {
            name: name.into(),
            transport: Transport::Stdio {
                command: command.into(),
                args: Vec::new(),
                env: BTreeMap::new(),
            },
            timeout_ms: DEFAULT_TIMEOUT_MS,
            egress_zone: None,
            proxy: ProxySettings::default(),
        }
    }

    /// Configuration for an HTTP endpoint.
    pub fn http(name: impl Into<String>, url: impl Into<String>) -> Self {
        McpClientConfig {
            name: name.into(),
            transport: Transport::Http {
                url: url.into(),
                token: None,
            },
            timeout_ms: DEFAULT_TIMEOUT_MS,
            egress_zone: None,
            proxy: ProxySettings::default(),
        }
    }

    /// Route an HTTP endpoint through the configured proxy.
    #[must_use]
    pub fn with_proxy(mut self, proxy: ProxySettings) -> Self {
        self.proxy = proxy;
        self
    }

    /// Add a command line argument to a stdio transport.
    #[must_use]
    pub fn with_arg(mut self, arg: impl Into<String>) -> Self {
        if let Transport::Stdio { args, .. } = &mut self.transport {
            args.push(arg.into());
        }
        self
    }

    /// Override the per-request timeout.
    #[must_use]
    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = timeout_ms;
        self
    }
}

/// What an MCP server reported about itself during `initialize`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    /// `serverInfo.name`.
    pub name: String,
    /// `serverInfo.version`.
    pub version: String,
    /// The protocol revision the server answered with.
    pub protocol_version: String,
}

/// The decoded result of a `tools/call` request.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    /// All `text` content blocks, joined with `\n`.
    pub text: String,
    /// Whether the server flagged the call as failed.
    pub is_error: bool,
    /// The untouched `result` object.
    pub raw: Value,
}

/// Everything that can go wrong in the client.
#[derive(Debug, thiserror::Error)]
pub enum McpError {
    /// The transport itself failed: spawn, socket, framing, encoding.
    #[error("transport failure: {0}")]
    Transport(String),
    /// No response arrived within the configured timeout.
    #[error("the MCP server did not answer within {0} ms")]
    Timeout(u64),
    /// The peer violated the JSON-RPC contract.
    #[error("protocol violation: {0}")]
    Protocol(String),
    /// The server answered with a JSON-RPC error.
    #[error("the MCP server reported error {code}: {message}")]
    Rpc {
        /// Numeric JSON-RPC error code.
        code: i64,
        /// Human readable message from the server.
        message: String,
    },
    /// The connection ended before a response arrived.
    #[error("the MCP server closed the connection")]
    Closed,
    /// The endpoint refused the credentials (`401`/`403`).
    ///
    /// Kept apart from [`McpError::ProxyAuthentication`]: endpoint credentials and
    /// proxy credentials are fixed in different places.
    #[error("the MCP endpoint refused authentication (HTTP {status})")]
    Authentication {
        /// HTTP status of the refusal.
        status: u16,
    },
    /// An HTTP proxy demanded credentials (`407`).
    #[error("the HTTP proxy requires authentication: {}", mechanisms.join(", "))]
    ProxyAuthentication {
        /// Mechanisms the challenge offered, by name.
        mechanisms: Vec<String>,
    },
    /// The configured proxy could not be used.
    #[error("the HTTP proxy could not be used: {0}")]
    Proxy(String),
    /// The exchange was cancelled by the caller.
    #[error("the MCP exchange was cancelled")]
    Cancelled,
    /// The shared egress broker refused this exchange before transport.
    #[error(transparent)]
    EgressDenied(rc_network::egress::EgressDenial),
    /// An underlying I/O error.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl McpError {
    /// Add the operation that failed to the message.
    ///
    /// [`McpError::Timeout`], [`McpError::Closed`] and [`McpError::Io`] carry no
    /// free-form text and keep their variant, so callers can match on them
    /// whatever layer produced the failure.
    #[must_use]
    pub fn with_context(self, context: &str) -> Self {
        match self {
            McpError::Timeout(ms) => McpError::Timeout(ms),
            McpError::Io(error) => McpError::Io(error),
            McpError::Closed => McpError::Closed,
            McpError::Authentication { status } => McpError::Authentication { status },
            McpError::Cancelled => McpError::Cancelled,
            McpError::EgressDenied(denial) => McpError::EgressDenied(denial),
            McpError::ProxyAuthentication { mechanisms } => {
                McpError::ProxyAuthentication { mechanisms }
            }
            McpError::Proxy(message) => McpError::Proxy(format!("{message} ({context})")),
            McpError::Rpc { code, message } => McpError::Rpc {
                code,
                message: format!("{message} ({context})"),
            },
            McpError::Transport(message) => McpError::Transport(format!("{message} ({context})")),
            McpError::Protocol(message) => McpError::Protocol(format!("{message} ({context})")),
        }
    }

    pub(crate) fn from_rpc(error: RpcError) -> Self {
        McpError::Rpc {
            code: error.code,
            message: error.message,
        }
    }
}

/// A connected MCP client.
///
/// Construct it with [`McpClient::connect`] (real transport) or
/// [`McpClient::connect_with_io`] (any reader/writer pair, which is how the test
/// suite drives a scripted server).
pub struct McpClient {
    config: McpClientConfig,
    channel: Channel,
    control: StreamControl,
    next_id: u64,
    server_info: Option<ServerInfo>,
    published_tools: Result<Vec<Value>, String>,
    closed: bool,
    /// Whether the handshake completed, so a farewell is only sent to a server
    /// that accepted us. A refused connection is never retried or chatted to.
    established: bool,
}

impl std::fmt::Debug for McpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpClient")
            .field("name", &self.config.name)
            .field("transport", &transport_kind(&self.config.transport))
            .field("server_info", &self.server_info)
            .field("tools", &self.published_tools.as_ref().map(Vec::len).ok())
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

/// A short label for a transport, used in `Debug` output.
fn transport_kind(transport: &Transport) -> &'static str {
    match transport {
        Transport::Stdio { .. } => "stdio",
        Transport::Http { .. } => "http",
    }
}

impl McpClient {
    /// Create a bounded egress broker for a host-approved HTTP endpoint and policy.
    pub fn endpoint_egress(
        config: &McpClientConfig,
        policy: rc_core::policy::Policy,
        zone: rc_network::egress::Zone,
    ) -> Result<rc_network::egress::EgressBroker, McpError> {
        let Transport::Http { url, .. } = &config.transport else {
            return Err(McpError::Transport(
                "MCP egress is only used for HTTP endpoints".into(),
            ));
        };
        let destination = rc_network::egress::LogicalDestination::parse(url)
            .map_err(|error| McpError::Transport(error.to_string()))?;
        crate::http::endpoint_egress(&destination, policy, zone)
    }

    /// Connect, run the `initialize` handshake and fetch the tool list.
    pub fn connect(config: &McpClientConfig) -> Result<Self, McpError> {
        Self::connect_controlled(config, StreamControl::default())
    }

    /// Connect with a cancellation handle that the caller can use during the handshake.
    pub fn connect_controlled(
        config: &McpClientConfig,
        control: StreamControl,
    ) -> Result<Self, McpError> {
        Self::connect_configured(config, control, "ui:mcp")
    }

    /// Connect to a configured local endpoint with the host's audit attribution.
    pub fn connect_configured(
        config: &McpClientConfig,
        control: StreamControl,
        origin: &str,
    ) -> Result<Self, McpError> {
        Self::connect_inner(config, control, None, origin)
    }

    /// Connect using an owner-configured egress broker. The broker decides every HTTP exchange.
    pub fn connect_with_egress(
        config: &McpClientConfig,
        control: StreamControl,
        egress: Arc<rc_network::egress::EgressBroker>,
        origin: &str,
    ) -> Result<Self, McpError> {
        Self::connect_inner(config, control, Some(egress), origin)
    }

    fn connect_inner(
        config: &McpClientConfig,
        control: StreamControl,
        egress: Option<Arc<rc_network::egress::EgressBroker>>,
        origin: &str,
    ) -> Result<Self, McpError> {
        if control.is_cancelled() {
            return Err(McpError::Cancelled);
        }
        let channel = match &config.transport {
            Transport::Stdio { command, args, env } => {
                Channel::Io(IoChannel::spawn(command, args, env)?)
            }
            Transport::Http { url, token } => {
                let timeout = Duration::from_millis(config.timeout_ms.max(1));
                Channel::Http(Box::new(HttpChannel::new(
                    url,
                    token.clone(),
                    config.proxy.clone(),
                    timeout,
                    control.clone(),
                    egress,
                    origin,
                )?))
            }
        };
        Self::finish_connect(config.clone(), channel, control)
    }

    /// Connect over an arbitrary reader/writer pair that carries
    /// newline-delimited JSON-RPC.
    ///
    /// This is the transport the stdio mode uses, exposed so that tests (and
    /// unusual embeddings such as a WebSocket bridge) can drive the client with
    /// a scripted peer. The handshake runs exactly as in [`McpClient::connect`]:
    /// `initialize` (request), `notifications/initialized`, `tools/list`.
    pub fn connect_with_io<R, W>(
        config: &McpClientConfig,
        reader: R,
        writer: W,
    ) -> Result<Self, McpError>
    where
        R: BufRead + Send + 'static,
        W: Write + Send + 'static,
    {
        let channel = Channel::Io(IoChannel::from_parts(
            reader,
            writer,
            None,
            Arc::new(Mutex::new(String::new())),
        )?);
        Self::finish_connect(config.clone(), channel, StreamControl::default())
    }

    fn finish_connect(
        config: McpClientConfig,
        channel: Channel,
        control: StreamControl,
    ) -> Result<Self, McpError> {
        let mut client = McpClient {
            config,
            channel,
            control,
            next_id: 1,
            server_info: None,
            published_tools: Ok(Vec::new()),
            closed: false,
            established: false,
        };
        client.handshake()?;
        client.established = true;
        Ok(client)
    }

    fn handshake(&mut self) -> Result<(), McpError> {
        let params = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": self.config.name,
                "version": env!("CARGO_PKG_VERSION"),
            },
        });
        let result = self.rpc("initialize", Some(params))?;
        self.server_info = parse_server_info(&result);
        self.channel
            .notify(&jsonrpc::notification("notifications/initialized", None))
            .map_err(|error| error.with_context("while completing the MCP handshake"))?;
        // A server may legitimately publish no tools; a failing tools/list must
        // not invalidate the handshake that just succeeded.
        self.published_tools = self.fetch_tool_list().map_err(|error| error.to_string());
        Ok(())
    }

    fn fetch_tool_list(&mut self) -> Result<Vec<Value>, McpError> {
        const MAX_PAGES: usize = 16;
        const MAX_TOOLS: usize = 4096;
        let mut tools = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut params = None;
        for _ in 0..MAX_PAGES {
            let result = self.rpc("tools/list", params)?;
            let page = tool_list_page(&result)?;
            if tools.len() + page.len() > MAX_TOOLS {
                break;
            }
            tools.extend_from_slice(page);
            match result.get("nextCursor") {
                None => return Ok(tools),
                Some(Value::String(cursor)) if seen.insert(cursor.clone()) => {
                    params = Some(json!({ "cursor": cursor }));
                }
                _ => {
                    return Err(McpError::Protocol(
                        "invalid or repeated `tools/list` cursor".into(),
                    ));
                }
            }
        }
        Err(McpError::Protocol(
            "`tools/list` exceeded its discovery limit".into(),
        ))
    }

    /// The exact configured connection used to discover and invoke tools.
    pub fn configuration(&self) -> &McpClientConfig {
        &self.config
    }

    /// A handle that stops the current exchange when cancelled.
    ///
    /// The HTTP transport closes its socket; the stdio transport stops waiting for
    /// its reader. A cancelled request may still be running on the server, which is
    /// why the client never retries it silently.
    pub fn control(&self) -> StreamControl {
        self.control.clone()
    }

    /// The session id the HTTP transport received, for diagnostics and evidence.
    pub fn session_id(&self) -> Option<&str> {
        match &self.channel {
            Channel::Http(http) => http.session_id(),
            Channel::Io(_) => None,
        }
    }

    /// The protocol revision the HTTP transport negotiated, when it reported one.
    pub fn protocol_version(&self) -> Option<&str> {
        match &self.channel {
            Channel::Http(http) => http.protocol_version(),
            Channel::Io(_) => None,
        }
    }

    /// Complete wire definitions, with discovery errors distinguished from an empty list.
    pub fn published_tools(&self) -> Result<&[Value], &str> {
        self.published_tools.as_deref().map_err(String::as_str)
    }

    /// What the server said about itself during `initialize`.
    pub fn server_info(&self) -> Option<ServerInfo> {
        self.server_info.clone()
    }

    /// The tools reported by the server's `tools/list`.
    pub fn tools(&self) -> Vec<ToolDescriptor> {
        tool_descriptors(self.published_tools().unwrap_or_default())
    }

    /// Whether [`McpClient::close`] was already called.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Call a tool and decode its content blocks.
    ///
    /// A tool-level failure does **not** produce `Err`: the server answers with
    /// `isError: true` and the client reports that in [`ToolResult::is_error`].
    /// Only transport, timeout and JSON-RPC errors are `Err`.
    pub fn call_tool(&mut self, name: &str, args: Value) -> Result<ToolResult, McpError> {
        let params = json!({ "name": name, "arguments": args });
        let result = self.rpc("tools/call", Some(params))?;
        Ok(decode_tool_result(result))
    }

    /// List the resources the server exposes.
    pub fn list_resources(&mut self) -> Result<Vec<Value>, McpError> {
        let result = self.rpc("resources/list", None)?;
        match result.get("resources") {
            Some(Value::Array(items)) => Ok(items.clone()),
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(_) => Err(McpError::Protocol(
                "`resources/list` returned a `resources` member that is not an array".to_string(),
            )),
        }
    }

    /// List the prompt templates the server publishes.
    ///
    /// A server that does not implement `prompts/list` answers with an error; the caller treats
    /// that as "this server publishes no prompts" rather than as a broken server, because the
    /// capability is optional in MCP.
    pub fn list_prompts(&mut self) -> Result<Vec<Value>, McpError> {
        let result = self.rpc("prompts/list", None)?;
        match result.get("prompts") {
            Some(Value::Array(items)) => Ok(items.clone()),
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(_) => Err(McpError::Protocol(
                "`prompts/list` returned a `prompts` member that is not an array".to_string(),
            )),
        }
    }

    /// Read one resource and return its text, e.g. a help topic loaded from
    /// `rcommander://help/<topic>/<lang>`.
    pub fn read_resource(&mut self, uri: &str) -> Result<String, McpError> {
        let result = self.rpc("resources/read", Some(json!({ "uri": uri })))?;
        let contents = result
            .get("contents")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                McpError::Protocol("`resources/read` returned no `contents` array".to_string())
            })?;
        let mut text = String::new();
        for item in contents {
            if let Some(part) = item.get("text").and_then(Value::as_str) {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(part);
            }
        }
        Ok(text)
    }

    /// Shut the connection down: send `shutdown`, then `exit`, then release the
    /// child process (if any).
    ///
    /// Best effort — a server that ignores `shutdown` is still killed off, so
    /// the only errors come from the transport teardown itself, which is why
    /// this rarely fails.
    pub fn close(mut self) -> Result<(), McpError> {
        self.shutdown_best_effort();
        self.closed = true;
        Ok(())
    }

    fn shutdown_best_effort(&mut self) {
        // A server that refused the handshake must not receive further traffic:
        // rejected credentials are never replayed, and no farewell is invented.
        if self.closed || !self.established {
            return;
        }
        let id = self.next_id;
        let _ = self.channel.notify(&jsonrpc::request(id, "shutdown", None));
        let _ = self.channel.notify(&jsonrpc::notification("exit", None));
    }

    fn rpc(&mut self, method: &str, params: Option<Value>) -> Result<Value, McpError> {
        let id = self.next_id;
        self.next_id += 1;
        let request = jsonrpc::request(id, method, params);
        let timeout = Duration::from_millis(self.config.timeout_ms.max(1));
        let control = self.control.clone();
        self.channel
            .transact(&request, timeout, &control)
            .map_err(|error| error.with_context(&format!("while calling `{method}`")))
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        self.shutdown_best_effort();
        self.closed = true;
        self.channel.close();
    }
}

/// Extract [`ServerInfo`] from an `initialize` result.
fn parse_server_info(result: &Value) -> Option<ServerInfo> {
    let protocol_version = result
        .get("protocolVersion")
        .and_then(Value::as_str)?
        .to_string();
    let info = result.get("serverInfo");
    Some(ServerInfo {
        name: info
            .and_then(|info| info.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        version: info
            .and_then(|info| info.get("version"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        protocol_version,
    })
}

fn tool_list_page(result: &Value) -> Result<&[Value], McpError> {
    result
        .get("tools")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| McpError::Protocol("`tools/list` returned no `tools` array".into()))
}

fn tool_descriptors(items: &[Value]) -> Vec<ToolDescriptor> {
    items.iter().filter_map(ToolDescriptor::from_json).collect()
}

/// Decode a `tools/call` result into [`ToolResult`].
fn decode_tool_result(result: Value) -> ToolResult {
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut text = String::new();
    if let Some(blocks) = result.get("content").and_then(Value::as_array) {
        for block in blocks {
            if let Some(part) = block.get("text").and_then(Value::as_str) {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(part);
            }
        }
    } else if let Some(part) = result.as_str() {
        // Tolerate servers that answer with a bare string.
        text.push_str(part);
    }
    ToolResult {
        text,
        is_error,
        raw: result,
    }
}

/// Interpret one incoming line as a JSON-RPC response; server notifications and
/// requests are skipped (`None`).
fn decode_response_line(line: &str) -> Result<Option<RpcResponse>, McpError> {
    let value: Value = serde_json::from_str(line).map_err(|error| {
        McpError::Protocol(format!(
            "the MCP server sent invalid JSON `{}`: {error}",
            shorten(line)
        ))
    })?;
    decode_response_value(&value)
}

fn decode_response_value(value: &Value) -> Result<Option<RpcResponse>, McpError> {
    if !value.is_object() {
        return Err(McpError::Protocol(
            "the MCP server sent a JSON value that is not a JSON-RPC object".to_string(),
        ));
    }
    if value.get("method").is_some() {
        // A server-initiated notification or request: this client supports
        // neither, and skipping it keeps the wait loop alive.
        return Ok(None);
    }
    RpcResponse::from_value(value)
        .map(Some)
        .map_err(|error| McpError::Protocol(format!("malformed JSON-RPC response: {error}")))
}

/// First `n` characters of `text`, with an ellipsis when it was cut.
fn shorten(text: &str) -> String {
    const LIMIT: usize = 200;
    if text.chars().count() <= LIMIT {
        return text.to_string();
    }
    let mut out: String = text.chars().take(LIMIT).collect();
    out.push('…');
    out
}

// ---------------------------------------------------------------- transports

/// One live transport.
enum Channel {
    Io(IoChannel),
    Http(Box<HttpChannel>),
}

impl Channel {
    fn transact(
        &mut self,
        request: &Value,
        timeout: Duration,
        control: &StreamControl,
    ) -> Result<Value, McpError> {
        match self {
            Channel::Io(io) => io.transact(request, timeout, control),
            Channel::Http(http) => http.transact(request),
        }
    }

    fn notify(&mut self, message: &Value) -> Result<(), McpError> {
        match self {
            Channel::Io(io) => io.write_message(message),
            Channel::Http(http) => http.notify(message),
        }
    }

    fn close(&mut self) {
        match self {
            Channel::Io(io) => io.close(),
            Channel::Http(_) => (),
        }
    }
}

/// A message read by the stdio reader thread.
enum ReadEvent {
    Line(String),
    Failed(String),
    Eof,
}

/// Newline-delimited JSON-RPC over a reader/writer pair.
struct IoChannel {
    writer: Box<dyn Write + Send>,
    events: Receiver<ReadEvent>,
    child: Option<Child>,
    stderr_tail: Arc<Mutex<String>>,
}

impl IoChannel {
    /// Spawn `command` with piped stdio.
    fn spawn(
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
    ) -> Result<Self, McpError> {
        if command.trim().is_empty() {
            return Err(McpError::Transport(
                "the stdio transport needs a non-empty `command`".to_string(),
            ));
        }
        let mut process = Command::new(command);
        process
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, value) in env {
            process.env(key, value);
        }
        let mut child = process.spawn().map_err(|error| {
            McpError::Transport(format!(
                "could not start the MCP server `{command}`: {error}"
            ))
        })?;
        let Some(stdin) = child.stdin.take() else {
            let _ = child.kill();
            return Err(McpError::Transport(
                "the MCP server has no stdin pipe".to_string(),
            ));
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            return Err(McpError::Transport(
                "the MCP server has no stdout pipe".to_string(),
            ));
        };
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        if let Some(stderr) = child.stderr.take() {
            drain_stderr(stderr, Arc::clone(&stderr_tail));
        }
        Self::from_parts(BufReader::new(stdout), stdin, Some(child), stderr_tail)
    }

    /// Wrap an existing reader/writer pair and start the reader thread.
    fn from_parts<R, W>(
        mut reader: R,
        writer: W,
        child: Option<Child>,
        stderr_tail: Arc<Mutex<String>>,
    ) -> Result<Self, McpError>
    where
        R: BufRead + Send + 'static,
        W: Write + Send + 'static,
    {
        let (sender, events) = mpsc::channel();
        thread::Builder::new()
            .name("rc-agent-mcp-reader".to_string())
            .spawn(move || {
                let mut buffer: Vec<u8> = Vec::new();
                loop {
                    buffer.clear();
                    match reader.read_until(b'\n', &mut buffer) {
                        Ok(0) => {
                            let _ = sender.send(ReadEvent::Eof);
                            return;
                        }
                        Ok(_) => {
                            let line = String::from_utf8_lossy(&buffer);
                            let line = line.trim();
                            if line.is_empty() {
                                continue;
                            }
                            if sender.send(ReadEvent::Line(line.to_string())).is_err() {
                                return;
                            }
                        }
                        Err(error) => {
                            let _ = sender.send(ReadEvent::Failed(error.to_string()));
                            return;
                        }
                    }
                }
            })
            .map_err(|error| {
                McpError::Transport(format!("could not start the MCP reader thread: {error}"))
            })?;
        Ok(IoChannel {
            writer: Box::new(writer),
            events,
            child,
            stderr_tail,
        })
    }

    fn write_message(&mut self, message: &Value) -> Result<(), McpError> {
        let text = serde_json::to_string(message).map_err(|error| {
            McpError::Transport(format!("could not encode a JSON-RPC message: {error}"))
        })?;
        let outcome = self
            .writer
            .write_all(text.as_bytes())
            .and_then(|()| self.writer.write_all(b"\n"))
            .and_then(|()| self.writer.flush());
        outcome.map_err(|error| self.transport_error("writing to the MCP server failed", error))
    }

    fn transport_error(&self, context: &str, error: std::io::Error) -> McpError {
        let tail = self
            .stderr_tail
            .lock()
            .map(|tail| tail.trim().to_string())
            .unwrap_or_default();
        if tail.is_empty() {
            McpError::Transport(format!("{context}: {error}"))
        } else {
            McpError::Transport(format!("{context}: {error} (server stderr: {tail})"))
        }
    }

    fn transact(
        &mut self,
        request: &Value,
        timeout: Duration,
        control: &StreamControl,
    ) -> Result<Value, McpError> {
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        self.write_message(request)?;
        let deadline = Instant::now()
            .checked_add(timeout)
            .unwrap_or_else(Instant::now);
        loop {
            if control.is_cancelled() {
                return Err(McpError::Cancelled);
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(McpError::Timeout(timeout.as_millis() as u64));
            };
            if remaining.is_zero() {
                return Err(McpError::Timeout(timeout.as_millis() as u64));
            }
            // Poll in short slices so a cancellation is noticed while the server
            // is silent, not only when the request timeout expires.
            match self.events.recv_timeout(remaining.min(POLL_INTERVAL)) {
                Ok(ReadEvent::Line(line)) => {
                    let Some(response) = decode_response_line(&line)? else {
                        continue;
                    };
                    if response.id.as_ref() != Some(&id) {
                        // Late answer to an earlier request, or a response to a
                        // notification: not ours, keep waiting.
                        continue;
                    }
                    return response.into_result().map_err(McpError::from_rpc);
                }
                Ok(ReadEvent::Failed(message)) => {
                    return Err(McpError::Transport(format!(
                        "reading from the MCP server failed: {message}"
                    )));
                }
                Ok(ReadEvent::Eof) => return Err(McpError::Closed),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Err(McpError::Closed),
            }
        }
    }

    fn close(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Append the child's stderr to a bounded buffer for later error messages.
fn drain_stderr(mut stderr: impl Read + Send + 'static, tail: Arc<Mutex<String>>) {
    let _ = thread::Builder::new()
        .name("rc-agent-mcp-stderr".to_string())
        .spawn(move || {
            let mut buffer = [0u8; 1024];
            loop {
                match stderr.read(&mut buffer) {
                    Ok(0) | Err(_) => return,
                    Ok(read) => {
                        if let Ok(mut tail) = tail.lock() {
                            tail.push_str(&String::from_utf8_lossy(&buffer[..read]));
                            let overflow = tail.len().saturating_sub(STDERR_TAIL_LIMIT);
                            if overflow > 0 {
                                let mut cut = overflow;
                                while cut < tail.len() && !tail.is_char_boundary(cut) {
                                    cut += 1;
                                }
                                tail.drain(..cut);
                            }
                        }
                    }
                }
            }
        });
}

/// How many bytes of the child's stderr are kept for error messages.
const STDERR_TAIL_LIMIT: usize = 4096;

/// How long the stdio transport waits before it re-checks cancellation.
const POLL_INTERVAL: Duration = Duration::from_millis(40);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_results_join_text_blocks_and_keep_raw() {
        let raw = json!({
            "content": [{ "type": "text", "text": "one" }, { "type": "image" }, { "type": "text", "text": "two" }],
            "isError": true,
        });
        let result = decode_tool_result(raw.clone());
        assert_eq!(result.text, "one\ntwo");
        assert!(result.is_error);
        assert_eq!(result.raw, raw);

        let empty = decode_tool_result(json!({ "content": [] }));
        assert_eq!(empty.text, "");
        assert!(!empty.is_error);

        let bare = decode_tool_result(json!("just text"));
        assert_eq!(bare.text, "just text");
    }

    #[test]
    fn server_info_requires_a_protocol_version() {
        let info = parse_server_info(&json!({
            "protocolVersion": PROTOCOL_VERSION,
            "serverInfo": { "name": "demo", "version": "1.2.3" },
        }))
        .expect("complete");
        assert_eq!(info.name, "demo");
        assert_eq!(info.version, "1.2.3");
        assert_eq!(info.protocol_version, PROTOCOL_VERSION);
        assert!(parse_server_info(&json!({ "serverInfo": { "name": "x" } })).is_none());
    }

    #[test]
    fn tool_lists_ignore_entries_without_a_name() {
        let result = json!({
            "tools": [
                { "name": "a", "inputSchema": { "type": "object" } },
                { "title": "nameless" },
                "nonsense",
            ],
        });
        let tools = tool_descriptors(tool_list_page(&result).unwrap());
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "a");
        assert_eq!(tools[0].title, "a");
        assert_eq!(tools[0].input_schema, json!({ "type": "object" }));
        assert!(tool_list_page(&json!({})).is_err());
    }

    #[test]
    fn notifications_and_requests_from_the_server_are_skipped() {
        assert!(
            decode_response_line(r#"{"jsonrpc":"2.0","method":"notifications/message"}"#)
                .expect("skipped")
                .is_none()
        );
        assert!(
            decode_response_line(r#"{"jsonrpc":"2.0","id":9,"method":"ping"}"#)
                .expect("skipped")
                .is_none()
        );
        let response = decode_response_line(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#)
            .expect("parsed")
            .expect("a response");
        assert_eq!(response.id, Some(json!(1)));
    }

    #[test]
    fn protocol_violations_are_reported_not_panicked() {
        let error = decode_response_line("not json").expect_err("must fail");
        assert!(matches!(error, McpError::Protocol(_)));
        assert!(decode_response_line("[1,2]").is_err());
        assert!(decode_response_line(r#"{"jsonrpc":"2.0","id":1}"#).is_err());
    }

    #[test]
    fn rpc_errors_carry_code_and_message() {
        let error = McpError::from_rpc(RpcError::new(-32601, "unknown method `x`"));
        assert!(matches!(error, McpError::Rpc { code: -32601, .. }));
        let context = error.with_context("while calling `tools/list`");
        assert!(
            context.to_string().contains("while calling `tools/list`"),
            "{context}"
        );
        assert!(matches!(
            McpError::Timeout(5).with_context("x"),
            McpError::Timeout(5)
        ));
    }

    #[test]
    fn config_defaults_and_builders() {
        let config = McpClientConfig::stdio("panel", "npx").with_arg("server.js");
        assert_eq!(config.name, "panel");
        assert_eq!(config.timeout_ms, DEFAULT_TIMEOUT_MS);
        match &config.transport {
            Transport::Stdio { command, args, env } => {
                assert_eq!(command, "npx");
                assert_eq!(args, &vec!["server.js".to_string()]);
                assert!(env.is_empty());
            }
            other => panic!("unexpected transport {other:?}"),
        }
        let config = McpClientConfig::http("web", "http://127.0.0.1:1/mcp").with_timeout_ms(5);
        assert_eq!(config.timeout_ms, 5);
        assert_eq!(transport_kind(&config.transport), "http");
        assert_eq!(McpClientConfig::default().name, "rcommander");
    }

    #[test]
    fn long_text_is_shortened_for_messages() {
        let long = "x".repeat(500);
        let short = shorten(&long);
        assert!(short.ends_with('…'));
        assert_eq!(short.chars().count(), 201);
        assert_eq!(shorten("ok"), "ok");
    }
}
