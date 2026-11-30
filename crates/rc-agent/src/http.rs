//! Streamable HTTP transport for the MCP client (Phase 8 gaps / 16.31–32 / 37.1).
//!
//! This module holds only MCP's HTTP specifics. Connections, TLS, framing,
//! deadlines, cancellation and the proxy hop belong to `rc_network::http`, so the
//! MCP client no longer owns a second transport engine.
//!
//! What MCP adds on top of plain HTTP:
//!
//! * **Session identity.** A server may answer `initialize` with an
//!   `Mcp-Session-Id` header; every later request carries it back. The session is
//!   part of the connection, so two clients cannot share one accidentally.
//! * **Negotiated protocol version.** After `initialize`, requests carry
//!   `MCP-Protocol-Version` with the revision the server answered with.
//! * **Two response shapes.** A server may answer with one `application/json`
//!   response, or with a `text/event-stream` whose events each carry a message.
//!   Both are accepted, and every event is parsed as a JSON-RPC message: an event
//!   that is not a valid message is skipped, never mistaken for the answer.
//! * **Distinct authentication failures.** An endpoint refusal (`401`/`403`) and a
//!   proxy challenge (`407`) are reported separately, because they are fixed in
//!   different places.
//!
//! Everything is bounded: the number of events, the size of one event, the body
//! size overall, and the number of headers all have limits, and the transport's
//! deadline still applies to the whole exchange.

use crate::client::McpError;
use crate::jsonrpc::RpcResponse;
use rc_network::egress::{
    CallerScope, CallerSession, DenialReason, EgressBroker, EgressError, EgressRequest,
    EgressResponse, LogicalDestination, WebOperation,
};
use rc_network::http::{
    HttpError, HttpErrorKind, LineAction, ProxySettings, RequestOptions, ResponseHead,
    StreamControl,
};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

/// Largest response body accepted for one JSON-RPC exchange.
const MAX_BODY: usize = 8 * 1024 * 1024;

/// Largest number of events read from one event stream.
const MAX_EVENTS: usize = 256;

/// Largest data payload of one event.
const MAX_EVENT_BYTES: usize = 1024 * 1024;

/// How much of an error response body is kept for the message.
const ERROR_SAMPLE: usize = 2048;

/// One MCP endpoint.
pub(crate) struct HttpChannel {
    broker: Arc<EgressBroker>,
    caller: CallerSession,
    destination: LogicalDestination,
    proxy: ProxySettings,
    token: Option<String>,
    session: Option<String>,
    protocol: Option<String>,
    timeout: Duration,
    control: StreamControl,
}

impl std::fmt::Debug for HttpChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpChannel")
            .field("endpoint", &self.destination.origin())
            .field("authenticated", &self.token.is_some())
            .field("session", &self.session.is_some())
            .field("protocol", &self.protocol)
            .finish_non_exhaustive()
    }
}

impl HttpChannel {
    /// Open an endpoint: parse it, authorize exactly that origin, and keep the
    /// bearer token for this endpoint only.
    pub(crate) fn new(
        url: &str,
        token: Option<String>,
        proxy: ProxySettings,
        timeout: Duration,
        control: StreamControl,
        egress: Option<Arc<EgressBroker>>,
        origin: &str,
    ) -> Result<Self, McpError> {
        if let Some(token) = &token
            && (token.is_empty() || token.bytes().any(|byte| byte < 0x20 || byte == 0x7f))
        {
            return Err(McpError::Transport(
                "the bearer token contains a control character".to_string(),
            ));
        }
        let destination = LogicalDestination::parse(url)
            .map_err(|error| McpError::Transport(format!("unsupported MCP endpoint: {error}")))?;
        if token.is_some() && !destination.host().is_localhost() && !destination.is_tls() {
            return Err(McpError::Transport(
                "remote MCP bearer credentials require HTTPS".into(),
            ));
        }
        // The transport never authorizes itself. It used to build a private broker
        // from a *default* policy for a loopback endpoint, so the owner's deny list,
        // profile and pre-approvals did not apply and a grant nobody could see or
        // revoke authorized the exchange. An embedder must supply the broker.
        let Some(broker) = egress else {
            return Err(McpError::Transport(
                "the HTTP MCP transport needs the application's egress broker; a loopback \
                 endpoint is not authorized by itself"
                    .into(),
            ));
        };
        let caller = broker.admit(CallerScope::new(origin).allowing(&[WebOperation::Mcp]));
        Ok(HttpChannel {
            broker,
            caller,
            destination,
            proxy,
            token,
            session: None,
            protocol: None,
            timeout,
            control,
        })
    }

    /// The session id the server assigned, once it has answered `initialize`.
    pub(crate) fn session_id(&self) -> Option<&str> {
        self.session.as_deref()
    }

    /// The protocol revision the server negotiated.
    pub(crate) fn protocol_version(&self) -> Option<&str> {
        self.protocol.as_deref()
    }

    pub(crate) fn transact(&mut self, request: &Value) -> Result<Value, McpError> {
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let initializing = request.get("method").and_then(Value::as_str) == Some("initialize");
        let stream = self.open(request)?;
        let head = stream.head();
        if let Some(error) = status_error(&head) {
            let _ = stream.complete_limited(ERROR_SAMPLE);
            return Err(error);
        }
        let session = self.verify_identity(&head, initializing)?;
        let event_stream = head
            .headers
            .get("content-type")
            .is_some_and(|value| value.to_ascii_lowercase().contains("text/event-stream"));
        let result = if event_stream {
            self.read_event_stream(stream, &id)?
        } else {
            self.read_json(stream, &id)?
        };
        if initializing {
            let version = result
                .get("protocolVersion")
                .and_then(Value::as_str)
                .filter(|text| valid_identity(text, 32))
                .ok_or_else(|| McpError::Protocol("invalid MCP protocol revision".into()))?;
            if head
                .headers
                .get("mcp-protocol-version")
                .is_some_and(|value| value != version)
            {
                return Err(McpError::Protocol(
                    "the MCP handshake disagreed on the protocol revision".into(),
                ));
            }
            self.session = session;
            self.protocol = Some(version.to_string());
        }
        Ok(result)
    }

    /// Send a notification through its own permit.
    pub(crate) fn notify(&mut self, message: &Value) -> Result<(), McpError> {
        let stream = self.open(message)?;
        let head = stream.head();
        if let Some(error) = status_error(&head) {
            let _ = stream.complete_limited(ERROR_SAMPLE);
            return Err(error);
        }
        self.verify_identity(&head, false)?;
        stream
            .complete_limited(ERROR_SAMPLE)
            .map_err(|error| self.map_egress(error))?;
        Ok(())
    }

    fn open(&self, message: &Value) -> Result<EgressResponse<'_>, McpError> {
        let body = encode(message)?;
        let options = self.options()?;
        let request = EgressRequest::for_destination(WebOperation::Mcp, self.destination.clone())
            .with_timeout(self.timeout)
            .with_response_limit(MAX_BODY as u64)
            .with_request_limit(16 * 1024 * 1024);
        self.broker
            .authorize_controlled(&self.caller, request, &self.control)
            .map_err(|denial| self.map_egress(EgressError::Denied(denial)))?
            .post_mcp(self.proxy.clone(), &self.control, &body, &options)
            .map_err(|error| self.map_egress(error))
    }

    fn verify_identity(
        &self,
        head: &ResponseHead,
        initializing: bool,
    ) -> Result<Option<String>, McpError> {
        let session = head.headers.get("mcp-session-id");
        let protocol = head.headers.get("mcp-protocol-version");
        if session.is_some_and(|value| !valid_identity(value, 256))
            || protocol.is_some_and(|value| !valid_identity(value, 32))
            || (!initializing
                && (session.is_some_and(|value| Some(value) != self.session.as_deref())
                    || protocol.is_some_and(|value| Some(value) != self.protocol.as_deref())))
        {
            self.control.cancel();
            return Err(McpError::Protocol(
                "the MCP response changed or supplied an invalid session identity".into(),
            ));
        }
        Ok(session.map(str::to_string))
    }

    fn options(&self) -> Result<RequestOptions, McpError> {
        let mut options = RequestOptions::new()
            .accept("application/json, text/event-stream")
            .map_err(map_http)?
            .content_type("application/json")
            .map_err(map_http)?;
        if let Some(token) = &self.token {
            options = options
                .header("Authorization", &format!("Bearer {token}"))
                .map_err(map_http)?;
        }
        if let Some(session) = &self.session {
            options = options
                .header("Mcp-Session-Id", session)
                .map_err(map_http)?;
        }
        if let Some(protocol) = &self.protocol {
            options = options
                .header("MCP-Protocol-Version", protocol)
                .map_err(map_http)?;
        }
        Ok(options)
    }

    fn read_json(&self, stream: EgressResponse<'_>, id: &Value) -> Result<Value, McpError> {
        let response = stream
            .complete_limited(MAX_BODY)
            .map_err(|error| self.map_egress(error))?;
        decode_response(&response.body, id)
    }

    fn read_event_stream(&self, stream: EgressResponse<'_>, id: &Value) -> Result<Value, McpError> {
        let mut parser = EventParser::default();
        let mut found: Option<Result<Value, McpError>> = None;
        let mut failure: Option<McpError> = None;
        let outcome = stream.for_each_line(&mut |line| {
            let data = match parser.feed(line) {
                Ok(None) => return Ok(LineAction::Continue),
                Ok(Some(data)) => data,
                Err(error) => {
                    failure = Some(error);
                    return Ok(LineAction::Stop);
                }
            };
            // Every event is parsed as a message. An event that is not a JSON-RPC
            // message — malformed JSON, a progress notification, or an answer to an
            // earlier request — is skipped rather than accepted as this call's
            // answer.
            let Ok(value) = serde_json::from_str::<Value>(&data) else {
                return Ok(LineAction::Continue);
            };
            match decode_response_value(&value) {
                Ok(Some(response)) if response.id.as_ref() == Some(id) => {
                    found = Some(response.into_result().map_err(remote_rpc_error));
                    Ok(LineAction::Stop)
                }
                Ok(_) => Ok(LineAction::Continue),
                Err(error) => {
                    failure = Some(error);
                    Ok(LineAction::Stop)
                }
            }
        });
        outcome.map_err(|error| self.map_egress(error))?;
        match (found, failure) {
            (Some(result), _) => result,
            (None, Some(error)) => Err(error),
            (None, None) => Err(McpError::Closed),
        }
    }

    fn map_egress(&self, error: EgressError) -> McpError {
        match error {
            EgressError::Transport(error) => self.map_error(error),
            EgressError::Denied(denial) if matches!(denial.reason, DenialReason::Cancelled) => {
                McpError::Cancelled
            }
            EgressError::Denied(denial) => McpError::EgressDenied(denial),
            other => McpError::Transport(other.to_string()),
        }
    }

    fn map_error(&self, error: HttpError) -> McpError {
        match &error.kind {
            HttpErrorKind::Cancelled => McpError::Cancelled,
            HttpErrorKind::TimedOut => McpError::Timeout(self.timeout.as_millis() as u64),
            HttpErrorKind::ProxyAuthentication { schemes } => McpError::ProxyAuthentication {
                mechanisms: schemes.iter().map(|scheme| scheme_name(*scheme)).collect(),
            },
            HttpErrorKind::ProxyConfiguration(_) | HttpErrorKind::ProxyConnection => {
                McpError::Proxy(error.to_string())
            }
            HttpErrorKind::Denied => McpError::Transport(
                "the MCP endpoint is outside the approved destination scope".to_string(),
            ),
            HttpErrorKind::Tls => McpError::Transport(format!(
                "the MCP endpoint failed TLS verification: {}",
                error.message
            )),
            HttpErrorKind::Redirect => McpError::Transport(match &error.redirect {
                Some(location) => format!(
                    "the MCP endpoint redirected to {location}; authorize that endpoint explicitly"
                ),
                None => "the MCP endpoint redirected".to_string(),
            }),
            _ => McpError::Transport(error.to_string()),
        }
    }
}

impl Drop for HttpChannel {
    fn drop(&mut self) {
        self.broker.end_session(&self.caller);
    }
}

fn status_error(head: &ResponseHead) -> Option<McpError> {
    match head.status {
        200..=299 => None,
        status @ (401 | 403) => Some(McpError::Authentication { status }),
        407 => Some(McpError::ProxyAuthentication {
            mechanisms: proxy_mechanisms(&head.headers),
        }),
        status => Some(McpError::Transport(format!(
            "the MCP server answered with HTTP {status}"
        ))),
    }
}

fn valid_identity(value: &str, max_len: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_len
        && value.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

fn encode(message: &Value) -> Result<String, McpError> {
    serde_json::to_string(message).map_err(|error| {
        McpError::Transport(format!("could not encode a JSON-RPC message: {error}"))
    })
}

fn map_http(error: HttpError) -> McpError {
    McpError::Transport(format!("invalid MCP request header: {}", error.message))
}

/// Mechanisms a proxy challenge offered, by name.
fn proxy_mechanisms(headers: &rc_network::http::Headers) -> Vec<String> {
    headers
        .get("proxy-authenticate")
        .map(|value| {
            value
                .split(',')
                .filter_map(|item| item.split_whitespace().next())
                .map(|name| {
                    match name.to_ascii_lowercase().as_str() {
                        "basic" => "basic",
                        "digest" => "digest",
                        "ntlm" => "ntlm",
                        "negotiate" => "negotiate",
                        _ => "other",
                    }
                    .to_string()
                })
                .collect()
        })
        .unwrap_or_default()
}

fn scheme_name(scheme: rc_network::http::ProxyAuthScheme) -> String {
    use rc_network::http::ProxyAuthScheme;
    match scheme {
        ProxyAuthScheme::Basic => "basic",
        ProxyAuthScheme::Digest => "digest",
        ProxyAuthScheme::Ntlm => "ntlm",
        ProxyAuthScheme::Negotiate => "negotiate",
        ProxyAuthScheme::Other => "other",
    }
    .to_string()
}

/// Decode one JSON body as the answer to the request `id`.
fn decode_response(body: &str, id: &Value) -> Result<Value, McpError> {
    let value: Value = serde_json::from_str(body)
        .map_err(|_| McpError::Protocol("the MCP server answered with invalid JSON".into()))?;
    let Some(response) = decode_response_value(&value)? else {
        return Err(McpError::Protocol(
            "the MCP server answered with a notification instead of a response".to_string(),
        ));
    };
    if response.id.as_ref() != Some(id) {
        return Err(McpError::Protocol(
            "the MCP response id did not match the request".into(),
        ));
    }
    response.into_result().map_err(remote_rpc_error)
}

fn remote_rpc_error(error: crate::jsonrpc::RpcError) -> McpError {
    McpError::Rpc {
        code: error.code,
        message: "remote JSON-RPC error".into(),
    }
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
        .map_err(|_| McpError::Protocol("malformed JSON-RPC response".into()))
}

/// One server-sent event under construction.
#[derive(Debug, Default)]
struct EventParser {
    data: String,
    events: usize,
    bytes: usize,
}

impl EventParser {
    /// Feed one line; returns the complete event data when a blank line ends it.
    fn feed(&mut self, line: &str) -> Result<Option<String>, McpError> {
        if line.is_empty() {
            if self.data.is_empty() {
                return Ok(None);
            }
            let data = std::mem::take(&mut self.data);
            self.events += 1;
            if self.events > MAX_EVENTS {
                return Err(McpError::Protocol(
                    "the MCP event stream carried too many events".to_string(),
                ));
            }
            return Ok(Some(data));
        }
        // Comments start with a colon; fields use `name: value` with one optional
        // leading space in the value.
        if line.starts_with(':') {
            return Ok(None);
        }
        let (name, value) = match line.split_once(':') {
            Some((name, value)) => (name, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        if name != "data" {
            // `event`, `id` and `retry` are accepted and ignored: they do not
            // change how a message is decoded, and this client does not reconnect.
            return Ok(None);
        }
        self.bytes = self.bytes.saturating_add(value.len());
        if self.bytes > MAX_EVENT_BYTES {
            return Err(McpError::Protocol(
                "an MCP event exceeded its size limit".to_string(),
            ));
        }
        if !self.data.is_empty() {
            self.data.push('\n');
        }
        self.data.push_str(value);
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_network::egress::{EgressGrant, OriginScope, Zone};

    #[test]
    fn events_are_parsed_from_data_lines_only() {
        let mut parser = EventParser::default();
        assert_eq!(parser.feed("event: message").unwrap(), None);
        assert_eq!(parser.feed(": keep-alive").unwrap(), None);
        assert_eq!(parser.feed("data: {\"a\":1}").unwrap(), None);
        assert_eq!(parser.feed("").unwrap(), Some("{\"a\":1}".to_string()));
        // A blank line with no data is not an event.
        assert_eq!(parser.feed("").unwrap(), None);
        // Multiple data lines belong to one event, joined with newlines.
        assert_eq!(parser.feed("data: one").unwrap(), None);
        assert_eq!(parser.feed("data: two").unwrap(), None);
        assert_eq!(parser.feed("").unwrap(), Some("one\ntwo".to_string()));
    }

    #[test]
    fn event_limits_are_enforced() {
        let mut parser = EventParser::default();
        let big = "x".repeat(MAX_EVENT_BYTES + 1);
        assert!(parser.feed(&format!("data: {big}")).is_err());

        let mut parser = EventParser::default();
        for index in 0..=MAX_EVENTS {
            parser.feed("data: {}").unwrap();
            let outcome = parser.feed("");
            if index >= MAX_EVENTS {
                assert!(outcome.is_err(), "event {index} should be over the limit");
            }
        }
    }

    #[test]
    fn a_bad_event_is_not_accepted_as_an_answer() {
        // An event that is not JSON, and one that is JSON but not a response, both
        // leave the caller still waiting.
        assert!(decode_response_value(&serde_json::json!("nonsense")).is_err());
        assert_eq!(
            decode_response_value(&serde_json::json!({
                "jsonrpc": "2.0",
                "method": "notifications/progress"
            }))
            .unwrap(),
            None
        );
    }

    #[test]
    fn identifiers_must_match_the_request() {
        assert!(
            decode_response(
                r#"{"jsonrpc":"2.0","id":2,"result":{}}"#,
                &serde_json::json!(1)
            )
            .is_err()
        );
        assert!(
            decode_response(
                r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
                &serde_json::json!(1)
            )
            .is_ok()
        );
        assert!(decode_response("not json", &serde_json::json!(1)).is_err());
        assert!(
            decode_response(r#"{"jsonrpc":"2.0","method":"x"}"#, &serde_json::json!(1)).is_err()
        );
    }

    /// A test-owned broker that approves exactly one loopback endpoint.
    ///
    /// A fixture must say which endpoint it authorizes; the transport no longer
    /// invents one, which is what "the transport never authorizes itself" means.
    fn fixture_broker(url: &str) -> Arc<EgressBroker> {
        let broker = EgressBroker::new(
            Arc::new(rc_core::policy::Policy::for_user_profile(None)),
            Arc::new(rc_network::dns::SystemResolver),
        );
        broker
            .grant(
                EgressGrant::new("fixture", "test endpoint", &[WebOperation::Mcp])
                    .origin(OriginScope::from_url(url).unwrap())
                    .zones(&[Zone::Loopback])
                    .requests(16),
            )
            .unwrap();
        Arc::new(broker)
    }

    #[test]
    fn an_http_channel_never_authorizes_itself() {
        let error = HttpChannel::new(
            "http://127.0.0.1:8931/mcp",
            None,
            ProxySettings::Direct,
            Duration::from_secs(1),
            StreamControl::default(),
            None,
            "test",
        )
        .expect_err("a loopback endpoint is not authorized without a broker");
        assert!(error.to_string().contains("egress broker"), "{error}");
    }

    #[test]
    fn mechanisms_and_versions_are_reported_without_headers_leaking() {
        let mut headers = rc_network::http::Headers::default();
        headers.push("mcp-protocol-version", "2025-06-18");
        let mut channel = HttpChannel::new(
            "http://127.0.0.1:8931/mcp",
            None,
            ProxySettings::Direct,
            Duration::from_secs(1),
            StreamControl::default(),
            Some(fixture_broker("http://127.0.0.1:8931/mcp")),
            "test",
        )
        .unwrap();
        channel.protocol = Some("2025-06-18".into());
        let head = ResponseHead {
            status: 200,
            retry_after_seconds: None,
            headers,
        };
        assert!(channel.verify_identity(&head, false).is_ok());
        let mut headers = rc_network::http::Headers::default();
        headers.push("proxy-authenticate", "NTLM, unknown-secret");
        assert_eq!(proxy_mechanisms(&headers), ["ntlm", "other"]);
    }

    #[test]
    fn a_configured_endpoint_keeps_its_path_prefix() {
        let channel = HttpChannel::new(
            "http://127.0.0.1:8931/mcp",
            None,
            ProxySettings::Direct,
            Duration::from_secs(1),
            StreamControl::default(),
            Some(fixture_broker("http://127.0.0.1:8931/mcp")),
            "test",
        )
        .unwrap();
        assert_eq!(channel.destination.path(), "/mcp");
        assert!(channel.session_id().is_none());
        let bare = HttpChannel::new(
            "https://example.test",
            Some("token".to_string()),
            ProxySettings::Direct,
            Duration::from_secs(1),
            StreamControl::default(),
            Some(Arc::new(EgressBroker::new(
                Arc::new(rc_core::policy::Policy::restrictive()),
                Arc::new(rc_network::dns::SystemResolver),
            ))),
            "test",
        );
        if cfg!(any(
            target_os = "linux",
            target_os = "windows",
            target_os = "macos"
        )) {
            assert_eq!(bare.unwrap().destination.path(), "/");
        } else {
            assert!(bare.is_err());
        }
    }

    #[test]
    fn control_characters_in_a_token_are_refused() {
        assert!(
            HttpChannel::new(
                "http://127.0.0.1:1/mcp",
                Some("bad\ntoken".to_string()),
                ProxySettings::Direct,
                Duration::from_secs(1),
                StreamControl::default(),
                None,
                "test",
            )
            .is_err()
        );
        assert!(
            HttpChannel::new(
                "ftp://example.test/mcp",
                None,
                ProxySettings::Direct,
                Duration::from_secs(1),
                StreamControl::default(),
                None,
                "test",
            )
            .is_err()
        );
    }
}
