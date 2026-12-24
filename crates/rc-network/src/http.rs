//! Bounded HTTP/1.1 framing and verified desktop TLS for shared transport.

mod client;

pub use crate::proxy::ProxySettings;
pub use client::{AddressScope, Budget, Client, PhaseTimeouts, ResponseStream, Scope};

use crate::proxy::ProxyError;
use std::io::{BufRead, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Bounded, lower-cased response headers kept for protocol adapters.
///
/// The transport does not interpret these; an adapter such as the MCP client needs
/// a session id and a content type to speak its protocol. The set is bounded so a
/// hostile server cannot grow it without limit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Headers {
    entries: Vec<(String, String)>,
}

/// Most headers a response may carry before the head is refused.
pub const MAX_HEADERS: usize = 100;

impl Headers {
    /// Record one header value, lower-casing the name.
    ///
    /// Public so an adapter or a fixture can build the small set of headers it
    /// needs without the transport inventing an HTTP model for it.
    pub fn push(&mut self, name: &str, value: &str) {
        self.entries
            .push((name.to_ascii_lowercase(), value.to_string()));
    }

    /// One value by case-insensitive name.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// Every header, lower-cased names first.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// One HTTP response, decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: String,
    pub retry_after_seconds: Option<u64>,
    /// Response headers, bounded and lower-cased.
    pub headers: Headers,
}

/// The status line and headers of a response whose body is read separately.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResponseHead {
    pub status: u16,
    pub retry_after_seconds: Option<u64>,
    pub headers: Headers,
}

impl ResponseHead {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Monotonic transport/protocol phase observed by one in-flight request.
///
/// The phase is shared through [`StreamControl`] so generation telemetry and the
/// user interface can report what the request is actually doing without reading
/// provider-specific state. Keepalive/metadata activity never advances this to
/// `Generating`; only generated content does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum TransportPhase {
    #[default]
    Idle = 0,
    DnsResolution,
    ProxyConnection,
    Connecting,
    TlsHandshake,
    Uploading,
    AwaitingResponse,
    AwaitingContent,
    Reasoning,
    Generating,
    StreamInactive,
    Completed,
    Failed,
    Cancelled,
}

impl TransportPhase {
    pub fn code(self) -> &'static str {
        match self {
            Self::Idle => "transport.phase.idle",
            Self::DnsResolution => "transport.phase.dns",
            Self::ProxyConnection => "transport.phase.proxy",
            Self::Connecting => "transport.phase.connect",
            Self::TlsHandshake => "transport.phase.tls",
            Self::Uploading => "transport.phase.upload",
            Self::AwaitingResponse => "transport.phase.response",
            Self::AwaitingContent => "transport.phase.first_content",
            Self::Reasoning => "transport.phase.reasoning",
            Self::Generating => "transport.phase.generating",
            Self::StreamInactive => "transport.phase.inactive",
            Self::Completed => "transport.phase.completed",
            Self::Failed => "transport.phase.failed",
            Self::Cancelled => "transport.phase.cancelled",
        }
    }

    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::DnsResolution,
            2 => Self::ProxyConnection,
            3 => Self::Connecting,
            4 => Self::TlsHandshake,
            5 => Self::Uploading,
            6 => Self::AwaitingResponse,
            7 => Self::AwaitingContent,
            8 => Self::Reasoning,
            9 => Self::Generating,
            10 => Self::StreamInactive,
            11 => Self::Completed,
            12 => Self::Failed,
            13 => Self::Cancelled,
            _ => Self::Idle,
        }
    }
}

/// Extra request headers an adapter needs, validated before they are sent.
///
/// The transport owns `Host`, `Connection`, `Content-Length`, `Transfer-Encoding`
/// and the proxy hop, so an adapter cannot set them: a duplicated framing header
/// or a proxy credential injected by an adapter would break the transport's
/// invariants rather than extend them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequestOptions {
    accept: String,
    content_type: Option<String>,
    headers: Vec<(String, String)>,
}

impl RequestOptions {
    /// The defaults: JSON in, JSON out.
    pub fn new() -> Self {
        RequestOptions {
            accept: "application/json".to_string(),
            content_type: None,
            headers: Vec::new(),
        }
    }

    /// The `Accept` value to request.
    pub fn accept(mut self, value: &str) -> Result<Self, HttpError> {
        validate_header_value(value)?;
        self.accept = value.to_string();
        Ok(self)
    }

    /// The `Content-Type` of the request body, when one is sent.
    pub fn content_type(mut self, value: &str) -> Result<Self, HttpError> {
        validate_header_value(value)?;
        self.content_type = Some(value.to_string());
        Ok(self)
    }

    /// Add one header. Returns the error instead of silently dropping it.
    pub fn header(mut self, name: &str, value: &str) -> Result<Self, HttpError> {
        if self.headers.len() >= MAX_HEADERS {
            return Err(HttpError::new("too many request headers"));
        }
        if is_reserved_header(name) {
            return Err(HttpError::new(
                "the transport owns that request header and will not accept it",
            ));
        }
        validate_header_name(name)?;
        validate_header_value(value)?;
        self.headers.push((name.to_string(), value.to_string()));
        Ok(self)
    }

    /// Build the full header block for one request.
    fn header_block(
        &self,
        method: &str,
        request_target: &str,
        authority: &str,
        body: Option<&str>,
    ) -> String {
        let mut headers = format!(
            "{method} {request_target} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\nAccept: {}\r\n",
            self.accept
        );
        if let Some(body) = body {
            headers.push_str(&format!(
                "Content-Type: {}\r\nContent-Length: {}\r\n",
                self.content_type.as_deref().unwrap_or("application/json"),
                body.len()
            ));
        }
        for (name, value) in &self.headers {
            headers.push_str(&format!("{name}: {value}\r\n"));
        }
        headers.push_str("\r\n");
        headers
    }
}

/// Header names the transport manages itself.
fn is_reserved_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host"
            | "connection"
            | "content-length"
            | "transfer-encoding"
            | "proxy-authorization"
            | "proxy-authenticate"
            | "accept"
            | "content-type"
    )
}

/// A header name must be an RFC 9110 token.
fn validate_header_name(name: &str) -> Result<(), HttpError> {
    if name.is_empty()
        || name.len() > 128
        || !name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
    {
        return Err(HttpError::new("invalid request header name"));
    }
    Ok(())
}

/// A header value must not carry CR, LF or other control characters.
fn validate_header_value(value: &str) -> Result<(), HttpError> {
    if value.len() > MAX_HEADER_LINE {
        return Err(HttpError::new("request header value is too long"));
    }
    if value
        .bytes()
        .any(|byte| byte < 0x20 && byte != b'\t' || byte == 0x7f)
    {
        return Err(HttpError::new(
            "request header value contains a control character",
        ));
    }
    Ok(())
}

impl Response {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyAuthScheme {
    Basic,
    Digest,
    Ntlm,
    Negotiate,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HttpErrorKind {
    Protocol,
    Denied,
    Dns,
    Connection,
    ProxyConfiguration(ProxyError),
    ProxyConnection,
    ProxyAuthentication { schemes: Vec<ProxyAuthScheme> },
    Redirect,
    Tls,
    Budget,
    TimedOut,
    Cancelled,
}

/// Bounded untrusted response evidence, kept separate from diagnostics.
#[derive(Clone, PartialEq, Eq)]
pub struct ResponseNotice {
    pub status: u16,
    pub retry_after_seconds: Option<u64>,
    body: String,
}

impl ResponseNotice {
    pub fn body_sample(&self) -> &str {
        &self.body
    }
}

impl std::fmt::Debug for ResponseNotice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResponseNotice")
            .field("status", &self.status)
            .field("retry_after_seconds", &self.retry_after_seconds)
            .finish_non_exhaustive()
    }
}

/// Why a TLS handshake failed, as far as the platform reports it.
///
/// The distinction matters to a user: a trust failure needs an enterprise root,
/// a name mismatch needs a different address. The classification is a hint for
/// diagnostics — the handshake already failed, so nothing depends on it for
/// security.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlsFailure {
    /// The chain did not end in a trusted root.
    Trust,
    /// The certificate is valid but does not name this host.
    Name,
    /// The handshake failed for another reason.
    Handshake,
    /// TLS is not available on this platform or build.
    Unsupported,
}

impl TlsFailure {
    /// Classify a platform TLS error message.
    fn classify(message: &str) -> TlsFailure {
        let text = message.to_ascii_lowercase();
        if text.contains("not valid for")
            || text.contains("hostname")
            || text.contains("does not match")
        {
            TlsFailure::Name
        } else if text.contains("certificate")
            || text.contains("verify")
            || text.contains("self signed")
            || text.contains("unknown ca")
            || text.contains("issuer")
        {
            TlsFailure::Trust
        } else {
            TlsFailure::Handshake
        }
    }

    /// Stable machine-readable code for diagnostics.
    pub fn code(self) -> &'static str {
        match self {
            TlsFailure::Trust => "tls.trust",
            TlsFailure::Name => "tls.name",
            TlsFailure::Handshake => "tls.handshake",
            TlsFailure::Unsupported => "tls.unsupported",
        }
    }
}

/// The exact `Location` a server answered with, kept so an adapter can ask the
/// broker to authorize the next hop explicitly.
///
/// The query string of a signed CDN redirect is a credential. `Debug` therefore
/// prints only the sanitized evidence form, and the value is never placed in an
/// audit note, receipt or user-facing error.
#[derive(Clone, PartialEq, Eq)]
pub struct RedirectTarget(String);

impl RedirectTarget {
    /// The exact scheme/host/port/path and query for the next explicit authorization.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for RedirectTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("RedirectTarget")
            .field(&sanitize_location(&self.0).unwrap_or_default())
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpError {
    pub kind: HttpErrorKind,
    pub message: String,
    /// Bounded sample of an error response body, boxed so the common `Ok` path and
    /// every `Result<_, HttpError>` stays small.
    pub notice: Option<Box<ResponseNotice>>,
    /// TLS failure classification, when the failure was in TLS.
    pub tls: Option<TlsFailure>,
    /// Sanitized redirect target when the server answered with a redirect.
    ///
    /// The transport never follows it. It reports the destination so the caller
    /// can authorize that destination explicitly, and the value is reduced to
    /// scheme/host/port/path: it can never carry credentials or a query string.
    pub redirect: Option<String>,
    /// Exact redirect location for an explicit follow-up authorization. Its
    /// `Debug` hides the query; callers must not log or persist `as_str()`.
    pub redirect_target: Option<RedirectTarget>,
    /// The monotonic transport phase in which this failure happened, when known.
    pub phase: Option<TransportPhase>,
}

impl HttpError {
    fn new(message: impl Into<String>) -> Self {
        Self::classified(HttpErrorKind::Protocol, message)
    }

    /// Build an error with a specific kind, for adapters and fixtures.
    pub fn classified(kind: HttpErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            notice: None,
            redirect: None,
            redirect_target: None,
            tls: None,
            phase: None,
        }
    }

    /// Attach the phase in which the failure happened, if it is not already known.
    pub fn with_phase(mut self, phase: TransportPhase) -> Self {
        if self.phase.is_none() {
            self.phase = Some(phase);
        }
        self
    }

    /// A TLS handshake failure with its classification.
    fn tls(failure: TlsFailure) -> Self {
        let mut error = Self::classified(
            HttpErrorKind::Tls,
            "TLS connection or certificate verification failed",
        );
        error.tls = Some(failure);
        error
    }

    /// A refused redirect: the transport refuses, and reports where it pointed.
    fn redirect(location: Option<&str>) -> Self {
        let mut error = Self::classified(
            HttpErrorKind::Redirect,
            "HTTP redirect requires new destination authorization",
        );
        error.redirect = location.and_then(sanitize_location);
        // Keep the exact target (without any fragment) for the caller's explicit
        // re-authorization. Length and control characters are bounded here so a
        // hostile header cannot become an unbounded allocation or a new header.
        error.redirect_target = location
            .map(str::trim)
            .filter(|value| {
                !value.is_empty()
                    && value.len() <= 4096
                    && !value.chars().any(|c| c.is_control())
                    && (value.starts_with("http://")
                        || value.starts_with("https://")
                        || value.starts_with('/'))
            })
            .map(|value| RedirectTarget(value.split('#').next().unwrap_or(value).to_string()));
        error
    }

    fn proxy(error: ProxyError) -> Self {
        Self::classified(HttpErrorKind::ProxyConfiguration(error), error.to_string())
    }

    fn with_notice(response: Response) -> Self {
        let mut error = Self::new(format!("the server answered HTTP {}", response.status));
        error.notice = Some(Box::new(ResponseNotice {
            status: response.status,
            retry_after_seconds: response.retry_after_seconds,
            body: response.body,
        }));
        error
    }
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for HttpError {}

/// A `host:port` target parsed from a base URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub port: u16,
    /// Path prefix the base URL carried (usually empty).
    pub prefix: String,
    tls: bool,
}

impl Target {
    /// Parse a base URL without credentials, query or fragment.
    pub fn parse(base_url: &str) -> Result<Target, HttpError> {
        let trimmed = base_url.trim().trim_end_matches('/');
        if trimmed.bytes().any(|b| !b.is_ascii_graphic()) || trimmed.contains(['\\', '?', '#']) {
            return Err(HttpError::new("invalid characters in provider base URL"));
        }
        let (tls, without_scheme) = match trimmed.split_once("://") {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https") => (true, rest),
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") => (false, rest),
            Some(_) => return Err(HttpError::new("unsupported provider URL scheme")),
            None => (false, trimmed),
        };
        if tls
            && !cfg!(any(
                target_os = "linux",
                target_os = "windows",
                target_os = "macos"
            ))
        {
            return Err(HttpError::new("HTTPS is not supported on this platform"));
        }
        let (authority, prefix) = match without_scheme.split_once('/') {
            Some((authority, rest)) => (authority, format!("/{rest}")),
            None => (without_scheme, String::new()),
        };
        if authority.is_empty() || authority.contains('@') {
            return Err(HttpError::new(
                "missing host or credentials in provider URL",
            ));
        }
        let default_port = if tls { 443 } else { 80 };
        let parse_port = |port: &str| {
            port.parse::<u16>()
                .ok()
                .filter(|port| *port != 0)
                .ok_or_else(|| HttpError::new("invalid provider port"))
        };
        let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
            let (host, tail) = rest
                .split_once(']')
                .ok_or_else(|| HttpError::new("invalid IPv6 authority"))?;
            host.parse::<std::net::Ipv6Addr>()
                .map_err(|_| HttpError::new("invalid IPv6 host"))?;
            let port = if tail.is_empty() {
                default_port
            } else {
                parse_port(
                    tail.strip_prefix(':')
                        .ok_or_else(|| HttpError::new("invalid IPv6 authority"))?,
                )?
            };
            (host.to_owned(), port)
        } else {
            let (host, port) = match authority.split_once(':') {
                Some((host, port)) => (host, parse_port(port)?),
                None => (authority, default_port),
            };
            if host.is_empty()
                || !host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
            {
                return Err(HttpError::new("invalid provider host"));
            }
            (host.to_owned(), port)
        };
        Ok(Target {
            host,
            port,
            prefix,
            tls,
        })
    }

    pub fn is_tls(&self) -> bool {
        self.tls
    }

    pub fn is_loopback(&self) -> bool {
        self.host
            .trim_end_matches('.')
            .eq_ignore_ascii_case("localhost")
            || self
                .host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.to_canonical().is_loopback())
    }

    fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    fn request_path(&self, path: &str) -> Result<String, HttpError> {
        if !path.starts_with('/')
            || path.starts_with("//")
            || path.bytes().any(|b| !b.is_ascii_graphic())
            || path.contains(['\\', '#'])
        {
            return Err(HttpError::new("invalid provider request path"));
        }
        Ok(format!("{}{}", self.prefix, path))
    }
}

/// Enforce the remaining request deadline on every I/O.
/// Windows cannot reliably interrupt a blocking receive by shutting down a
/// duplicated socket on another thread. Keep that platform's socket nonblocking
/// and wait in short, cancellable intervals, presenting blocking semantics to
/// HTTP framing and TLS. Other platforms retain the blocking fast path.
struct BudgetSocket {
    socket: TcpStream,
    expires: Instant,
    cancelled: Arc<AtomicBool>,
    control: StreamControl,
    inactivity: Option<Duration>,
    last_activity: Instant,
}

impl BudgetSocket {
    fn new(socket: TcpStream, expires: Instant, control: &StreamControl) -> std::io::Result<Self> {
        socket.set_nonblocking(cfg!(windows))?;
        Ok(Self {
            socket,
            expires,
            cancelled: control.cancelled.clone(),
            control: control.clone(),
            inactivity: None,
            last_activity: Instant::now(),
        })
    }

    fn set_deadline(&mut self, expires: Instant) {
        self.expires = expires;
    }

    fn set_inactivity(&mut self, inactivity: Option<Duration>) {
        self.inactivity = inactivity;
        self.last_activity = Instant::now();
    }

    fn remaining(&self) -> std::io::Result<Duration> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(std::io::ErrorKind::ConnectionAborted.into());
        }
        let now = Instant::now();
        let wait = self.expires.saturating_duration_since(now);
        if wait.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        if let Some(inactivity) = self.inactivity {
            let idle_left = (self.last_activity + inactivity).saturating_duration_since(now);
            if idle_left.is_zero() {
                self.control.set_phase(TransportPhase::StreamInactive);
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            return Ok(wait.min(idle_left));
        }
        Ok(wait)
    }

    fn note_activity(&mut self, bytes: usize) {
        if bytes > 0 {
            self.last_activity = Instant::now();
        }
    }

    #[cfg(windows)]
    fn poll_io(
        &mut self,
        mut operation: impl FnMut(&mut TcpStream) -> std::io::Result<usize>,
    ) -> std::io::Result<usize> {
        loop {
            let remaining = self.remaining()?;
            match operation(&mut self.socket) {
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(remaining.min(Duration::from_millis(10)));
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                result => return result,
            }
        }
    }
}

impl Read for BudgetSocket {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let result = {
            #[cfg(windows)]
            {
                self.poll_io(|socket| socket.read(bytes))
            }
            #[cfg(not(windows))]
            {
                self.socket.set_read_timeout(Some(self.remaining()?))?;
                self.socket.read(bytes)
            }
        };
        if let Ok(read) = &result {
            self.note_activity(*read);
        } else if let Err(error) = &result
            && matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            )
            && let Some(inactivity) = self.inactivity
            && Instant::now() >= self.last_activity + inactivity
        {
            self.control.set_phase(TransportPhase::StreamInactive);
        }
        result
    }
}

impl Write for BudgetSocket {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let result = {
            #[cfg(windows)]
            {
                self.poll_io(|socket| socket.write(bytes))
            }
            #[cfg(not(windows))]
            {
                self.socket.set_write_timeout(Some(self.remaining()?))?;
                self.socket.write(bytes)
            }
        };
        if let Ok(written) = &result {
            self.note_activity(*written);
        }
        result
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.socket.flush()
    }
}

/// A common byte stream. TLS leaves HTTP framing unchanged.
enum Wire {
    Plain(BudgetSocket),
    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
    Tls(Box<native_tls::TlsStream<BudgetSocket>>),
}

impl Wire {
    fn set_deadline(&mut self, expires: Instant) {
        match self {
            Self::Plain(stream) => stream.set_deadline(expires),
            #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
            Self::Tls(stream) => stream.get_mut().set_deadline(expires),
        }
    }

    fn set_inactivity(&mut self, inactivity: Option<Duration>) {
        match self {
            Self::Plain(stream) => stream.set_inactivity(inactivity),
            #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
            Self::Tls(stream) => stream.get_mut().set_inactivity(inactivity),
        }
    }
}

impl Read for Wire {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.read(buf),
            #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
            Self::Tls(stream) => stream.read(buf),
        }
    }
}

impl Write for Wire {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.write(buf),
            #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
            Self::Tls(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Plain(stream) => stream.flush(),
            #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
            Self::Tls(stream) => stream.flush(),
        }
    }
}

fn open_wire(target: &Target, stream: BudgetSocket, roots: &[Vec<u8>]) -> Result<Wire, HttpError> {
    if !target.tls {
        return Ok(Wire::Plain(stream));
    }
    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
    {
        let mut builder = native_tls::TlsConnector::builder();
        builder.min_protocol_version(Some(native_tls::Protocol::Tlsv12));
        for certificate in roots {
            let root = native_tls::Certificate::from_der(certificate).map_err(|_| {
                HttpError::classified(HttpErrorKind::Tls, "invalid configured TLS root")
            })?;
            builder.add_root_certificate(root);
        }
        let connector = builder.build().map_err(|_| {
            let mut error = HttpError::classified(HttpErrorKind::Tls, "TLS initialization failed");
            error.tls = Some(TlsFailure::Handshake);
            error
        })?;
        connector
            .connect(&target.host, stream)
            .map(|stream| Wire::Tls(Box::new(stream)))
            .map_err(|error| {
                // The platform message is classified, never echoed: diagnostics get
                // a typed reason, and the raw text stays out of the report.
                use native_tls::HandshakeError;
                let message = match error {
                    HandshakeError::Failure(error) => error.to_string(),
                    HandshakeError::WouldBlock(_) => String::new(),
                };
                HttpError::tls(if message.is_empty() {
                    TlsFailure::Handshake
                } else {
                    TlsFailure::classify(&message)
                })
            })
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        let _ = roots;
        Err(HttpError::tls(TlsFailure::Unsupported))
    }
}

/// Reduce a redirect target to `scheme://host[:port]/path`.
///
/// Anything that cannot be understood that way is reported as absent rather than
/// echoed: an unrecognized or hostile `Location` value must not become evidence.
fn sanitize_location(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.len() > 2048 {
        return None;
    }
    let (scheme, rest) = match value.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") => ("http", rest),
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https") => ("https", rest),
        Some(_) => return None,
        // A relative redirect stays on the same origin; the transport has no
        // origin of its own here, so it reports only the path it saw.
        None if value.starts_with('/') && !value.starts_with("//") => {
            return Some(format!(
                "(relative){}",
                value.split(['?', '#']).next().unwrap_or_default()
            ));
        }
        None => return None,
    };
    let rest = rest.split('#').next().unwrap_or_default();
    let rest = rest.split('?').next().unwrap_or_default();
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    Some(format!("{scheme}://{authority}{path}"))
}

fn configured_client(target: &Target) -> Result<Client, HttpError> {
    let addresses = if target.is_loopback() {
        AddressScope::Loopback
    } else {
        AddressScope::Configured
    };
    let scope = Scope::authorize(target.clone(), addresses, |_| true)?;
    Ok(Client::new(scope, ProxySettings::System))
}

/// POST to a caller-configured model endpoint.
pub fn post_json(
    target: &Target,
    path: &str,
    body: &str,
    timeout: Duration,
) -> Result<Response, HttpError> {
    configured_client(target)?.post_json(
        path,
        body,
        Budget::new(timeout),
        &StreamControl::default(),
    )
}

/// GET from a caller-configured model endpoint.
pub fn get(target: &Target, path: &str, timeout: Duration) -> Result<Response, HttpError> {
    configured_client(target)?.get(path, Budget::new(timeout), &StreamControl::default())
}

/// Owns only the active request socket; cancelling never kills the Ollama server.
#[derive(Clone, Debug, Default)]
pub struct StreamControl {
    cancelled: Arc<AtomicBool>,
    socket: Arc<Mutex<Option<TcpStream>>>,
    phase: Arc<AtomicU8>,
}

impl StreamControl {
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn cancel(&self) {
        self.phase
            .store(TransportPhase::Cancelled as u8, Ordering::Release);
        self.cancelled.store(true, Ordering::Release);
        if let Ok(mut slot) = self.socket.lock()
            && let Some(socket) = slot.take()
        {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    /// Record the currently active monotonic transport/protocol phase.
    pub fn set_phase(&self, phase: TransportPhase) {
        if !self.is_cancelled() {
            self.phase.store(phase as u8, Ordering::Release);
        }
    }

    /// The most recently recorded phase, or [`TransportPhase::Idle`].
    pub fn phase(&self) -> TransportPhase {
        TransportPhase::from_u8(self.phase.load(Ordering::Acquire))
    }

    fn attach(&self, stream: &TcpStream) -> Result<SocketGuard<'_>, HttpError> {
        let mut slot = self
            .socket
            .lock()
            .map_err(|_| HttpError::new("request lock poisoned"))?;
        if self.is_cancelled() {
            return Err(HttpError::new("request cancelled"));
        }
        if slot.is_some() {
            return Err(HttpError::new(
                "stream control already owns an active request",
            ));
        }
        *slot = Some(stream.try_clone().map_err(io_error)?);
        Ok(SocketGuard(self))
    }
}

struct SocketGuard<'a>(&'a StreamControl);

impl Drop for SocketGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.0.socket.lock() {
            *slot = None;
        }
    }
}

/// Stream a response from a caller-configured model endpoint.
pub fn post_json_stream(
    target: &Target,
    path: &str,
    body: &str,
    timeout: Duration,
    on_line: &mut dyn FnMut(&str),
) -> Result<(), HttpError> {
    configured_client(target)?.post_json_stream(
        path,
        body,
        Budget::new(timeout),
        &StreamControl::default(),
        on_line,
    )
}

/// Interactive callers retain their own response-wait/cancellation policy.
pub fn post_json_stream_controlled(
    target: &Target,
    path: &str,
    body: &str,
    timeout: Duration,
    control: &StreamControl,
    on_line: &mut dyn FnMut(&str),
) -> Result<(), HttpError> {
    let mut budget = Budget::new(Duration::from_secs(7200));
    budget.connect_timeout = timeout.min(Duration::from_secs(8));
    configured_client(target)?.post_json_stream(path, body, budget, control, on_line)
}

// Limits are transport safety ceilings, not model context or token limits.
const MAX_HEAD: usize = 64 * 1024;
const MAX_HEADER_LINE: usize = 8 * 1024;
const MAX_BODY: usize = 64 * 1024 * 1024;
const MAX_STREAM_LINE: usize = 1024 * 1024;
const ERROR_SAMPLE: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Framing {
    Length(usize),
    Chunked,
    UntilEof,
}

struct Head {
    status: u16,
    retry_after_seconds: Option<u64>,
    framing: Framing,
    proxy_auth: Vec<ProxyAuthScheme>,
    location: Option<String>,
    headers: Headers,
}

impl Head {
    fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Read a bounded CRLF-delimited protocol line without allocating attacker-selected sizes.
fn protocol_line(reader: &mut impl BufRead) -> Result<Vec<u8>, HttpError> {
    let mut line = Vec::new();
    reader
        .take((MAX_HEADER_LINE + 1) as u64)
        .read_until(b'\n', &mut line)
        .map_err(io_error)?;
    if line.len() > MAX_HEADER_LINE || !line.ends_with(b"\r\n") {
        return Err(HttpError::new("oversized or incomplete HTTP protocol line"));
    }
    line.truncate(line.len() - 2);
    Ok(line)
}

fn read_head(reader: &mut impl BufRead) -> Result<Head, HttpError> {
    let line = protocol_line(reader)?;
    let mut total = line.len() + 2;
    let status_line =
        std::str::from_utf8(&line).map_err(|_| HttpError::new("invalid HTTP status line"))?;
    let mut fields = status_line.split_whitespace();
    if !matches!(fields.next(), Some("HTTP/1.0" | "HTTP/1.1")) {
        return Err(HttpError::new("unsupported HTTP response version"));
    }
    let status = fields
        .next()
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|code| (200..600).contains(code))
        .ok_or_else(|| HttpError::new("unsupported or invalid HTTP status"))?;
    let mut length = None;
    let mut chunked = false;
    let mut retry_after_seconds = None;
    let mut proxy_auth = Vec::new();
    let mut location = None;
    let mut headers = Headers::default();
    loop {
        let line = protocol_line(reader)?;
        total += line.len() + 2;
        if total > MAX_HEAD {
            return Err(HttpError::new("HTTP response headers exceed limit"));
        }
        if line.is_empty() {
            break;
        }
        let line = std::str::from_utf8(&line).map_err(|_| HttpError::new("invalid HTTP header"))?;
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| HttpError::new("malformed HTTP header"))?;
        if name.is_empty() || name.bytes().any(|b| !b.is_ascii_graphic()) {
            return Err(HttpError::new("invalid HTTP header name"));
        }
        let value = value.trim();
        if headers.len() >= MAX_HEADERS {
            return Err(HttpError::new("HTTP response carries too many headers"));
        }
        headers.push(name, value);
        if name.eq_ignore_ascii_case("content-length") {
            if length.is_some() || value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(HttpError::new("ambiguous or invalid Content-Length"));
            }
            length = Some(
                value
                    .parse::<usize>()
                    .map_err(|_| HttpError::new("invalid Content-Length"))?,
            );
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            if chunked || !value.eq_ignore_ascii_case("chunked") {
                return Err(HttpError::new("unsupported Transfer-Encoding"));
            }
            chunked = true;
        } else if name.eq_ignore_ascii_case("proxy-authenticate") {
            for item in value.split(',') {
                let scheme = match item
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "basic" => ProxyAuthScheme::Basic,
                    "digest" => ProxyAuthScheme::Digest,
                    "ntlm" => ProxyAuthScheme::Ntlm,
                    "negotiate" => ProxyAuthScheme::Negotiate,
                    _ => ProxyAuthScheme::Other,
                };
                if !proxy_auth.contains(&scheme) {
                    proxy_auth.push(scheme);
                }
            }
        } else if name.eq_ignore_ascii_case("retry-after") {
            retry_after_seconds = value.parse::<u64>().ok();
        } else if name.eq_ignore_ascii_case("location") {
            if location.is_some() {
                return Err(HttpError::new("ambiguous Location header"));
            }
            if value.len() > 2048 {
                return Err(HttpError::new("oversized Location header"));
            }
            location = location.or_else(|| Some(value.to_string()));
        } else if name.eq_ignore_ascii_case("content-encoding")
            && !value.eq_ignore_ascii_case("identity")
        {
            return Err(HttpError::new("unsupported Content-Encoding"));
        }
    }
    if chunked && length.is_some() {
        return Err(HttpError::new("conflicting HTTP body framing"));
    }
    let framing = if status == 204 || status == 304 {
        Framing::Length(0)
    } else if chunked {
        Framing::Chunked
    } else if let Some(length) = length {
        Framing::Length(length)
    } else {
        Framing::UntilEof
    };
    Ok(Head {
        status,
        retry_after_seconds,
        framing,
        proxy_auth,
        location,
        headers,
    })
}

/// Deliver decoded body bytes in small blocks. For an error sample, stop exactly at the
/// sample limit without draining the rest. For successful responses, require complete framing.
fn read_body(
    reader: &mut impl BufRead,
    framing: Framing,
    limit: usize,
    sample: bool,
    emit: &mut dyn FnMut(&[u8]) -> Result<(), HttpError>,
) -> Result<(), HttpError> {
    let mut remaining = limit;
    let mut buffer = [0_u8; 8192];
    match framing {
        Framing::Length(length) => {
            if !sample && length > limit {
                return Err(HttpError::classified(
                    HttpErrorKind::Budget,
                    "HTTP response body exceeds limit",
                ));
            }
            read_fixed(reader, length.min(limit), &mut buffer, emit)
        }
        Framing::UntilEof => loop {
            if remaining == 0 {
                if sample || reader.fill_buf().map_err(io_error)?.is_empty() {
                    return Ok(());
                }
                return Err(HttpError::classified(
                    HttpErrorKind::Budget,
                    "HTTP response body exceeds limit",
                ));
            }
            let size = remaining.min(buffer.len());
            let n = reader.read(&mut buffer[..size]).map_err(io_error)?;
            if n == 0 {
                return Ok(());
            }
            remaining -= n;
            emit(&buffer[..n])?;
        },
        Framing::Chunked => loop {
            if sample && remaining == 0 {
                return Ok(());
            }
            let line = protocol_line(reader)?;
            let size_text = std::str::from_utf8(&line)
                .map_err(|_| HttpError::new("invalid HTTP chunk size"))?;
            let size_text = size_text.split(';').next().unwrap_or_default();
            if size_text.is_empty() || !size_text.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(HttpError::new("invalid HTTP chunk size"));
            }
            let size = usize::from_str_radix(size_text, 16)
                .map_err(|_| HttpError::new("invalid HTTP chunk size"))?;
            if size == 0 {
                let mut trailers = 0;
                loop {
                    let line = protocol_line(reader)?;
                    trailers += line.len() + 2;
                    if trailers > MAX_HEAD {
                        return Err(HttpError::new("HTTP trailers exceed limit"));
                    }
                    if line.is_empty() {
                        return Ok(());
                    }
                }
            }
            if !sample && size > remaining {
                return Err(HttpError::classified(
                    HttpErrorKind::Budget,
                    "HTTP response body exceeds limit",
                ));
            }
            let count = size.min(remaining);
            read_fixed(reader, count, &mut buffer, emit)?;
            remaining -= count;
            if sample && remaining == 0 {
                return Ok(());
            }
            let mut crlf = [0; 2];
            reader.read_exact(&mut crlf).map_err(io_error)?;
            if crlf != *b"\r\n" {
                return Err(HttpError::new("invalid HTTP chunk terminator"));
            }
        },
    }
}

fn read_fixed(
    reader: &mut impl Read,
    mut count: usize,
    buffer: &mut [u8],
    emit: &mut dyn FnMut(&[u8]) -> Result<(), HttpError>,
) -> Result<(), HttpError> {
    while count > 0 {
        let size = count.min(buffer.len());
        let n = reader.read(&mut buffer[..size]).map_err(io_error)?;
        if n == 0 {
            return Err(HttpError::new("truncated HTTP response body"));
        }
        emit(&buffer[..n])?;
        count -= n;
    }
    Ok(())
}

/// What a line consumer wants next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineAction {
    /// Keep reading.
    Continue,
    /// The consumer has what it needs; the transport stops and closes the socket.
    Stop,
}

/// Refuse more body than the consumer asked for.
/// Classify a reader/writer failure; an I/O timeout is reported as the typed
/// timeout/inactivity failure rather than a generic protocol error.
fn io_error(error: std::io::Error) -> HttpError {
    if matches!(
        error.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    ) {
        HttpError::classified(
            HttpErrorKind::TimedOut,
            "HTTP operation timed out or the response stream became inactive",
        )
    } else {
        HttpError::new(error.to_string())
    }
}

pub(crate) fn over_limit() -> HttpError {
    HttpError::classified(HttpErrorKind::Budget, "HTTP response body exceeds limit")
}

/// Deliver decoded body text one line at a time, stopping as soon as the consumer
/// says it is done. Empty lines are delivered too, because an event-stream message
/// ends with one; a trailing partial line is delivered at the end.
fn stream_lines(
    reader: &mut impl BufRead,
    framing: Framing,
    limit: usize,
    observe: &mut dyn FnMut(usize),
    on_line: &mut dyn FnMut(&str) -> Result<LineAction, HttpError>,
) -> Result<bool, HttpError> {
    let stopped = std::cell::Cell::new(false);
    let mut pending: Vec<u8> = Vec::new();
    let mut tail: Option<String> = None;
    let outcome = read_body(reader, framing, limit, false, &mut |part| {
        observe(part.len());
        for segment in part.split_inclusive(|byte| *byte == b'\n') {
            if pending.len() + segment.len() > MAX_STREAM_LINE {
                return Err(HttpError::new("protocol stream line exceeds limit"));
            }
            pending.extend_from_slice(segment);
            if segment.ends_with(b"\n") {
                let text = std::str::from_utf8(&pending)
                    .map_err(|_| HttpError::new("invalid UTF-8 in protocol stream"))?
                    .trim_end()
                    .to_string();
                pending.clear();
                if on_line(&text)? == LineAction::Stop {
                    stopped.set(true);
                    // Nothing after the consumer's message matters; refuse the
                    // rest of the body instead of decoding it.
                    return Err(over_limit());
                }
            }
        }
        Ok(())
    });
    if let Err(error) = outcome
        && !stopped.get()
    {
        return Err(error);
    }
    if !stopped.get() && !pending.is_empty() {
        tail = std::str::from_utf8(&pending)
            .ok()
            .map(|text| text.trim_end().to_string());
    }
    if let Some(text) = tail
        && on_line(&text)? == LineAction::Stop
    {
        stopped.set(true);
    }
    Ok(stopped.get())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;

    /// Collect every delivered line, which is what the streaming tests assert on.
    fn collect_lines(
        reader: &mut impl BufRead,
        framing: Framing,
        lines: &mut Vec<String>,
    ) -> Result<(), HttpError> {
        stream_lines(reader, framing, MAX_BODY, &mut |_| {}, &mut |line| {
            lines.push(line.to_owned());
            Ok(LineAction::Continue)
        })
        .map(|_| ())
    }

    #[test]
    fn silent_stream_can_be_cancelled() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let target = Target::parse(&format!("http://{addr}")).unwrap();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut buffer = [0; 1024];
            let _ = socket.read(&mut buffer).unwrap();
            ready_tx.send(()).unwrap();
            while matches!(socket.read(&mut buffer), Ok(n) if n > 0) {}
        });
        let control = StreamControl::default();
        let worker_control = control.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let result = post_json_stream_controlled(
                &target,
                "/api/chat",
                "{}",
                Duration::from_secs(1),
                &worker_control,
                &mut |_| {},
            );
            done_tx.send(result).unwrap();
        });
        ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(done_rx.recv_timeout(Duration::from_millis(50)).is_err());
        control.cancel();
        assert!(
            done_rx
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .is_err()
        );
        worker.join().unwrap();
        server.join().unwrap();
    }

    #[test]
    fn a_base_url_is_parsed_into_a_target() {
        let target = Target::parse("http://127.0.0.1:11434").unwrap();
        assert_eq!(target.host, "127.0.0.1");
        assert_eq!(target.port, 11434);
        assert!(target.prefix.is_empty());
        let with_path = Target::parse("127.0.0.1:8080/v1/").unwrap();
        assert_eq!(with_path.port, 8080);
        assert_eq!(with_path.prefix, "/v1");
        assert_eq!(Target::parse("example.com").unwrap().port, 80);
        #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
        {
            let tls = Target::parse("https://api.example.com/v1").unwrap();
            assert!(tls.is_tls());
            assert_eq!(tls.port, 443);
            assert_eq!(tls.prefix, "/v1");
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
        assert!(Target::parse("https://api.example.com").is_err());
        assert!(Target::parse("").is_err());
        assert!(Target::parse("http://host:notaport").is_err());
    }

    #[test]
    fn malformed_authorities_and_request_lines_are_refused() {
        for url in [
            "http://user:secret@host",
            "http://host:0",
            "http://host/a?b",
            "http://host/a#b",
            "http://host/a\r\nX:1",
            "http://[::1]bad",
            "http://::1",
        ] {
            assert!(Target::parse(url).is_err(), "{url}");
        }
        let target = Target::parse("http://[::1]:11434/v1").unwrap();
        assert_eq!(target.host, "::1");
        assert_eq!(target.authority(), "[::1]:11434");
        assert_eq!(target.request_path("/models").unwrap(), "/v1/models");
        for path in ["https://other", "//other", "/a\r\nX:1", "/a b"] {
            assert!(target.request_path(path).is_err(), "{path}");
        }
    }

    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
    #[test]
    fn tls_failure_does_not_send_a_plaintext_http_request() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let worker = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut first = [0; 1];
            socket.read_exact(&mut first).unwrap();
            // A TLS handshake record, not the first byte of GET or POST.
            assert_eq!(first[0], 0x16);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
        });
        let target = Target::parse(&format!("https://{addr}")).unwrap();
        assert!(get(&target, "/api/tags", Duration::from_secs(5)).is_err());
        worker.join().unwrap();
    }

    #[test]
    fn chunk_boundaries_preserve_utf8_and_extensions() {
        let mut body =
            std::io::Cursor::new(b"2;test=yes\r\nA\xc5\r\n3\r\n\xbe!\n\r\n0\r\nX-End: yes\r\n\r\n");
        let mut lines = Vec::new();
        collect_lines(&mut body, Framing::Chunked, &mut lines).unwrap();
        assert_eq!(lines, vec!["Až!"]);
    }

    #[test]
    fn fixed_length_stream_stops_at_the_declared_boundary() {
        let mut body = std::io::Cursor::new(b"ok\nextra");
        let mut lines = Vec::new();
        collect_lines(&mut body, Framing::Length(3), &mut lines).unwrap();
        assert_eq!(lines, vec!["ok"]);
        assert_eq!(body.position(), 3);
    }

    #[test]
    fn broken_or_ambiguous_framing_is_refused() {
        for head in [
            "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: no\r\n\r\n",
            "HTTP/1.1 200 OK\r\n",
        ] {
            assert!(read_head(&mut std::io::Cursor::new(head.as_bytes())).is_err());
        }
        for body in ["2\r\na", "1\r\naXX0\r\n\r\n", "1\r\na\r\n", "0\r\n"] {
            assert!(
                collect_lines(
                    &mut std::io::Cursor::new(body.as_bytes()),
                    Framing::Chunked,
                    &mut Vec::new(),
                )
                .is_err()
            );
        }
        assert!(
            collect_lines(
                &mut std::io::Cursor::new(b"a"),
                Framing::Length(2),
                &mut Vec::new(),
            )
            .is_err()
        );
    }

    #[test]
    fn declared_sizes_and_unterminated_lines_are_bounded() {
        let mut empty = std::io::Cursor::new(b"");
        assert!(read_body(&mut empty, Framing::Length(100), 10, false, &mut |_| Ok(())).is_err());
        let mut huge_chunk = std::io::Cursor::new(b"fffffff\r\n");
        assert!(
            read_body(
                &mut huge_chunk,
                Framing::Chunked,
                10,
                false,
                &mut |_| Ok(())
            )
            .is_err()
        );
        let mut line = std::io::Cursor::new(vec![b'a'; MAX_STREAM_LINE + 1]);
        assert!(collect_lines(&mut line, Framing::UntilEof, &mut Vec::new()).is_err());
        let mut head = std::io::Cursor::new(vec![b'a'; MAX_HEADER_LINE + 1]);
        assert!(read_head(&mut head).is_err());
    }

    #[test]
    fn chunked_error_notice_is_decoded_and_never_streamed_as_assistant_text() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let worker = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = [0; 2];
            reader.read_exact(&mut body).unwrap();
            reader.get_mut().write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 300\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nwait\r\n0\r\n\r\n").unwrap();
        });
        let target = Target::parse(&format!("http://{addr}")).unwrap();
        let mut lines = Vec::new();
        let error = post_json_stream(
            &target,
            "/api/chat",
            "{}",
            Duration::from_secs(5),
            &mut |line| lines.push(line.to_owned()),
        )
        .unwrap_err();
        assert!(lines.is_empty());
        let notice = error.notice.unwrap();
        assert_eq!(notice.retry_after_seconds, Some(300));
        worker.join().unwrap();
    }

    fn phase_client(addr: std::net::SocketAddr) -> Client {
        let target = Target::parse(&format!("http://{addr}")).unwrap();
        let scope = Scope::authorize(target, AddressScope::Loopback, |_| true).unwrap();
        Client::new(scope, ProxySettings::Direct)
    }

    fn read_small_request(socket: &mut TcpStream) {
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut request = Vec::new();
        let mut buffer = [0_u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let Ok(read) = socket.read(&mut buffer) else {
                return;
            };
            if read == 0 {
                return;
            }
            request.extend_from_slice(&buffer[..read]);
        }
    }

    #[test]
    fn stream_inactivity_during_body_is_a_typed_phase_timeout() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            read_small_request(&mut socket);
            let _ = socket.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nhello",
            );
            let _ = socket.flush();
            std::thread::sleep(Duration::from_millis(350));
            let _ = socket.write_all(b"world");
        });
        let client = phase_client(addr);
        let mut budget = Budget::new(Duration::from_secs(5));
        budget.phase_timeouts.stream_inactivity = Duration::from_millis(80);
        let control = StreamControl::default();
        let started = Instant::now();
        let error = client.get("/", budget, &control).unwrap_err();
        assert_eq!(error.kind, HttpErrorKind::TimedOut, "{error:?}");
        assert_eq!(error.phase, Some(TransportPhase::StreamInactive));
        assert_eq!(control.phase(), TransportPhase::StreamInactive);
        assert!(started.elapsed() < Duration::from_secs(2));
        server.join().unwrap();
    }

    #[test]
    fn waiting_for_the_first_response_has_its_own_phase_deadline() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            read_small_request(&mut socket);
            std::thread::sleep(Duration::from_millis(350));
            let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        });
        let client = phase_client(addr);
        let mut budget = Budget::new(Duration::from_secs(5));
        budget.phase_timeouts.first_response = Duration::from_millis(80);
        let control = StreamControl::default();
        let started = Instant::now();
        let error = client.get("/", budget, &control).unwrap_err();
        assert_eq!(error.kind, HttpErrorKind::TimedOut, "{error:?}");
        assert_eq!(error.phase, Some(TransportPhase::AwaitingResponse));
        assert_eq!(control.phase(), TransportPhase::AwaitingResponse);
        assert!(started.elapsed() < Duration::from_secs(2));
        server.join().unwrap();
    }
    #[test]
    fn error_sample_stops_without_allocating_or_draining_the_advertised_chunk() {
        let mut body = std::io::Cursor::new(b"fffffff\r\nwait");
        let mut sample = Vec::new();
        read_body(&mut body, Framing::Chunked, 4, true, &mut |part| {
            sample.extend_from_slice(part);
            Ok(())
        })
        .unwrap();
        assert_eq!(sample, b"wait");
    }
}
