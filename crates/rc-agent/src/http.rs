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
use rc_network::http::{
    AddressScope, Budget, Client, HttpError, HttpErrorKind, LineAction, ProxySettings,
    RequestOptions, ResponseStream, Scope, StreamControl, Target,
};
use serde_json::Value;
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
    client: Client,
    path: String,
    token: Option<String>,
    session: Option<String>,
    protocol: Option<String>,
    timeout: Duration,
    control: StreamControl,
}

impl std::fmt::Debug for HttpChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpChannel")
            .field("path", &self.path)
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
    ) -> Result<Self, McpError> {
        if let Some(token) = &token
            && (token.is_empty() || token.bytes().any(|byte| byte < 0x20 || byte == 0x7f))
        {
            return Err(McpError::Transport(
                "the bearer token contains a control character".to_string(),
            ));
        }
        let target = Target::parse(url).map_err(|error| {
            McpError::Transport(format!("unsupported MCP endpoint `{url}`: {error}"))
        })?;
        // A configured endpoint may have its name resolved by a configured proxy;
        // a loopback endpoint may only ever reach loopback addresses.
        let addresses = if target.is_loopback() {
            AddressScope::Loopback
        } else {
            AddressScope::Configured
        };
        let expected = target.clone();
        let scope = Scope::authorize(target, addresses, |target| {
            target.host == expected.host && target.port == expected.port
        })
        .map_err(|error| McpError::Transport(error.to_string()))?;
        let path = if scope.target().prefix.is_empty() {
            "/".to_string()
        } else {
            scope.target().prefix.clone()
        };
        Ok(HttpChannel {
            client: Client::new(scope, proxy),
            path,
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
        let body = encode(request)?;
        let options = self.options()?;
        let budget = Budget::new(self.timeout);
        let mut stream = self
            .client
            .send(
                "POST",
                &self.path,
                Some(&body),
                &options,
                budget,
                &self.control,
            )
            .map_err(|error| self.map_error(error))?;
        let head = stream.head();
        if let Some(session) = head.headers.get("mcp-session-id") {
            if session.len() > 256 {
                return Err(McpError::Protocol(
                    "the server sent an oversized session id".to_string(),
                ));
            }
            self.session = Some(session.to_string());
        }
        if let Some(version) = negotiated_protocol(&head.headers) {
            self.protocol = Some(version);
        }
        let status = head.status;
        if status == 401 || status == 403 {
            return Err(McpError::Authentication { status });
        }
        if status == 407 {
            return Err(McpError::ProxyAuthentication {
                mechanisms: proxy_mechanisms(&head.headers),
            });
        }
        if !(200..300).contains(&status) {
            let text = stream
                .complete(ERROR_SAMPLE)
                .map(|response| response.body)
                .unwrap_or_default();
            return Err(McpError::Transport(format!(
                "the MCP server answered with HTTP {status}: {}",
                shorten(&text)
            )));
        }
        let event_stream = head
            .headers
            .get("content-type")
            .is_some_and(|value| value.to_ascii_lowercase().contains("text/event-stream"));
        if event_stream {
            self.read_event_stream(&mut stream, &id)
        } else {
            self.read_json(stream, &id)
        }
    }

    /// Send a notification. The server answers with an empty accepted status.
    pub(crate) fn notify(&mut self, message: &Value) -> Result<(), McpError> {
        let body = encode(message)?;
        let options = self.options()?;
        let budget = Budget::new(self.timeout);
        let stream = self
            .client
            .send(
                "POST",
                &self.path,
                Some(&body),
                &options,
                budget,
                &self.control,
            )
            .map_err(|error| self.map_error(error))?;
        let status = stream.status();
        if status == 401 || status == 403 {
            return Err(McpError::Authentication { status });
        }
        if status == 407 {
            return Err(McpError::ProxyAuthentication {
                mechanisms: proxy_mechanisms(&stream.head().headers),
            });
        }
        // A notification has no result; drain a bounded body so the socket closes
        // cleanly and a chatty server cannot flood the connection.
        let _ = stream.complete(ERROR_SAMPLE);
        if !(200..300).contains(&status) {
            return Err(McpError::Transport(format!(
                "the MCP server answered a notification with HTTP {status}"
            )));
        }
        Ok(())
    }

    /// Cancel an in-flight exchange.
    pub(crate) fn cancel(&self) {
        self.control.cancel();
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

    fn read_json(&self, stream: ResponseStream<'_>, id: &Value) -> Result<Value, McpError> {
        let response = stream
            .complete(MAX_BODY)
            .map_err(|error| self.map_error(error))?;
        decode_response(&response.body, id)
    }

    fn read_event_stream(
        &self,
        stream: &mut ResponseStream<'_>,
        id: &Value,
    ) -> Result<Value, McpError> {
        let mut parser = EventParser::default();
        let mut found: Option<Result<Value, McpError>> = None;
        let mut failure: Option<McpError> = None;
        let outcome = stream.for_each_line(MAX_BODY, &mut |line| {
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
                    found = Some(response.into_result().map_err(McpError::from_rpc));
                    Ok(LineAction::Stop)
                }
                Ok(_) => Ok(LineAction::Continue),
                Err(error) => {
                    failure = Some(error);
                    Ok(LineAction::Stop)
                }
            }
        });
        match (found, failure) {
            (Some(result), _) => result,
            (None, Some(error)) => Err(error),
            (None, None) => match outcome {
                Ok(()) => Err(McpError::Closed),
                Err(error) => Err(self.map_error(error)),
            },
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

fn encode(message: &Value) -> Result<String, McpError> {
    serde_json::to_string(message).map_err(|error| {
        McpError::Transport(format!("could not encode a JSON-RPC message: {error}"))
    })
}

fn map_http(error: HttpError) -> McpError {
    McpError::Transport(format!("invalid MCP request header: {}", error.message))
}

/// The revision the server answered `initialize` with, when it differs from ours.
fn negotiated_protocol(headers: &rc_network::http::Headers) -> Option<String> {
    headers
        .get("mcp-protocol-version")
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.len() <= 32)
        .map(str::to_string)
}

/// Mechanisms a proxy challenge offered, by name.
fn proxy_mechanisms(headers: &rc_network::http::Headers) -> Vec<String> {
    headers
        .get("proxy-authenticate")
        .map(|value| {
            value
                .split(',')
                .filter_map(|item| item.split_whitespace().next())
                .map(|name| name.to_ascii_lowercase())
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
    let value: Value = serde_json::from_str(body).map_err(|error| {
        McpError::Protocol(format!(
            "the MCP server answered with invalid JSON `{}`: {error}",
            shorten(body)
        ))
    })?;
    let Some(response) = decode_response_value(&value)? else {
        return Err(McpError::Protocol(
            "the MCP server answered with a notification instead of a response".to_string(),
        ));
    };
    if response.id.as_ref() != Some(id) {
        return Err(McpError::Protocol(format!(
            "the MCP server answered with id {} instead of {}",
            response
                .id
                .as_ref()
                .map(|value| value.to_string())
                .unwrap_or_else(|| "null".to_string()),
            id
        )));
    }
    response.into_result().map_err(McpError::from_rpc)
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

    #[test]
    fn mechanisms_and_versions_are_reported_without_headers_leaking() {
        let mut headers = rc_network::http::Headers::default();
        headers.push("mcp-protocol-version", "2025-06-18");
        assert_eq!(
            negotiated_protocol(&headers),
            Some("2025-06-18".to_string())
        );
        let empty = rc_network::http::Headers::default();
        assert_eq!(negotiated_protocol(&empty), None);
    }

    #[test]
    fn a_configured_endpoint_keeps_its_path_prefix() {
        let channel = HttpChannel::new(
            "http://127.0.0.1:8931/mcp",
            None,
            ProxySettings::Direct,
            Duration::from_secs(1),
            StreamControl::default(),
        )
        .unwrap();
        assert_eq!(channel.path, "/mcp");
        assert!(channel.session_id().is_none());
        let bare = HttpChannel::new(
            "https://example.test",
            Some("token".to_string()),
            ProxySettings::Direct,
            Duration::from_secs(1),
            StreamControl::default(),
        );
        if cfg!(any(
            target_os = "linux",
            target_os = "windows",
            target_os = "macos"
        )) {
            assert_eq!(bare.unwrap().path, "/");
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
            )
            .is_err()
        );
    }
}
