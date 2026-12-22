use super::{
    BudgetSocket, ERROR_SAMPLE, Framing, Head, HttpError, HttpErrorKind, LineAction, MAX_BODY,
    RequestOptions, Response, ResponseHead, SocketGuard, StreamControl, Target, Wire, open_wire,
    read_body, read_head, stream_lines,
};
use crate::dns::{Resolver, SystemResolver};
use crate::proxy::{self, Environment, ProxySettings, Route};
use std::io::{BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddressScope {
    /// Explicitly configured origin. A configured proxy may resolve its name.
    Configured,
    /// Same-device service. Only loopback addresses and direct transport are permitted.
    Loopback,
    /// Check results against approved addresses before dialing. An HTTP proxy
    /// cannot make unobservable DNS decisions for a pinned hostname.
    Pinned(Vec<IpAddr>),
}

/// A capability bound to one origin and path prefix after the caller's policy check.
#[derive(Clone, Debug)]
pub struct Scope {
    target: Target,
    addresses: AddressScope,
}

impl Scope {
    pub fn authorize(
        target: Target,
        addresses: AddressScope,
        permit: impl FnOnce(&Target) -> bool,
    ) -> Result<Self, HttpError> {
        if !permit(&target) || matches!(addresses, AddressScope::Loopback) && !target.is_loopback()
        {
            return Err(HttpError::classified(
                HttpErrorKind::Denied,
                "destination is outside the approved scope",
            ));
        }
        Ok(Self { target, addresses })
    }

    // Only the CONNECT authority changes. TLS and HTTP still use the original origin.
    fn proxy_authority(&self) -> Result<String, HttpError> {
        let target = &self.target;
        let AddressScope::Pinned(approved) = &self.addresses else {
            return Ok(target.authority());
        };
        let address = match target.host.parse::<IpAddr>() {
            Ok(ip) => approved.contains(&ip).then_some(ip),
            Err(_) if target.is_tls() => approved.first().copied(),
            Err(_) => None,
        };
        address
            .map(|ip| SocketAddr::new(ip, target.port).to_string())
            .ok_or_else(|| {
                HttpError::classified(
                    HttpErrorKind::Denied,
                    "proxy DNS cannot verify a pinned destination",
                )
            })
    }

    pub fn target(&self) -> &Target {
        &self.target
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Budget {
    pub timeout: Duration,
    pub connect_timeout: Duration,
    pub request_bytes: usize,
    pub response_bytes: usize,
}

impl Budget {
    pub fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            connect_timeout: timeout.min(Duration::from_secs(8)),
            request_bytes: 16 * 1024 * 1024,
            response_bytes: MAX_BODY,
        }
    }
}

/// The parts of one request, so the exchange keeps a readable signature.
struct Request<'r> {
    method: &'r str,
    path: &'r str,
    body: Option<&'r str>,
    options: &'r RequestOptions,
}

/// The HTTP adapter accepts only a previously authorized logical destination.
///
/// Name resolution goes through the shared bounded resolver, so a caller that
/// uses many clients at once still cannot create unbounded resolver threads.
pub struct Client {
    scope: Scope,
    proxy: ProxySettings,
    environment: Option<Environment>,
    #[cfg(test)]
    test_system_report: Option<proxy::SystemProxyReport>,
    roots: Vec<Vec<u8>>,
    resolver: Arc<dyn Resolver>,
}

impl Client {
    pub fn new(scope: Scope, proxy: ProxySettings) -> Self {
        Self {
            scope,
            proxy,
            environment: None,
            #[cfg(test)]
            test_system_report: None,
            roots: Vec::new(),
            resolver: Arc::new(SystemResolver),
        }
    }

    /// Use a specific resolver, which is how fixtures simulate changed answers.
    pub fn with_resolver(mut self, resolver: Arc<dyn Resolver>) -> Self {
        self.resolver = resolver;
        self
    }

    /// Supply a fixed environment, useful for embedders and isolated fixtures.
    pub fn with_environment(mut self, environment: Environment) -> Self {
        self.environment = Some(environment);
        self
    }

    #[cfg(test)]
    fn with_test_system_report(mut self, report: proxy::SystemProxyReport) -> Self {
        self.test_system_report = Some(report);
        self
    }

    /// Add an owner-approved DER trust root alongside the native roots.
    pub fn with_root_certificate_der(mut self, certificate: Vec<u8>) -> Self {
        self.roots.push(certificate);
        self
    }

    pub fn route(&self) -> Result<Route, HttpError> {
        let current;
        let environment = if let Some(value) = &self.environment {
            value
        } else if self.scope.target.is_loopback() {
            // Raw proxy environment cannot alter or break purely local model requests.
            current = Environment::default();
            &current
        } else {
            current = Environment::current().map_err(HttpError::proxy)?;
            &current
        };
        #[cfg(test)]
        if let Some(report) = &self.test_system_report {
            return proxy::resolve_with_test_report(
                &self.proxy,
                environment,
                &self.scope.target,
                self.scope.target.is_loopback(),
                report.clone(),
            )
            .map_err(HttpError::proxy);
        }
        proxy::resolve(
            &self.proxy,
            environment,
            &self.scope.target,
            self.scope.target.is_loopback(),
        )
        .map_err(HttpError::proxy)
    }

    pub fn get(
        &self,
        path: &str,
        budget: Budget,
        control: &StreamControl,
    ) -> Result<Response, HttpError> {
        self.complete("GET", path, None, budget, control)
    }

    pub fn post_json(
        &self,
        path: &str,
        body: &str,
        budget: Budget,
        control: &StreamControl,
    ) -> Result<Response, HttpError> {
        self.complete("POST", path, Some(body), budget, control)
    }

    pub fn post_json_stream(
        &self,
        path: &str,
        body: &str,
        budget: Budget,
        control: &StreamControl,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<(), HttpError> {
        let expires = deadline(budget.timeout);
        let options = RequestOptions::new();
        let request = Request {
            method: "POST",
            path,
            body: Some(body),
            options: &options,
        };
        let result = self
            .exchange(&request, &budget, expires, control)
            .and_then(|stream| stream.lines(budget.response_bytes.min(MAX_BODY), on_line));
        check_exit(result, expires, control)
    }

    fn complete(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
        budget: Budget,
        control: &StreamControl,
    ) -> Result<Response, HttpError> {
        let expires = deadline(budget.timeout);
        let request = Request {
            method,
            path,
            body,
            options: &RequestOptions::new(),
        };
        let result = self
            .exchange(&request, &budget, expires, control)
            .and_then(|stream| stream.complete(budget.response_bytes.min(MAX_BODY)));
        check_exit(result, expires, control)
    }

    /// Perform one request and return the response head plus a body reader.
    ///
    /// Adapters that speak a protocol above HTTP use this to inspect the status and
    /// headers before reading a framed body (an event stream, for example).
    pub fn send<'a>(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
        options: &RequestOptions,
        budget: Budget,
        control: &'a StreamControl,
    ) -> Result<ResponseStream<'a>, HttpError> {
        let expires = deadline(budget.timeout);
        let request = Request {
            method,
            path,
            body,
            options,
        };
        let result = self.exchange(&request, &budget, expires, control);
        check_exit(result, expires, control)
    }

    fn exchange<'a>(
        &self,
        request: &Request<'_>,
        budget: &Budget,
        expires: Instant,
        control: &'a StreamControl,
    ) -> Result<ResponseStream<'a>, HttpError> {
        let Request {
            method,
            path,
            body,
            options,
        } = *request;
        let target = &self.scope.target;
        let path = target.request_path(path)?;
        if path.len().saturating_add(body.map_or(0, str::len)) > budget.request_bytes {
            return Err(HttpError::classified(
                HttpErrorKind::Budget,
                "HTTP request exceeds its byte budget",
            ));
        }
        check_exit(Ok(()), expires, control)?;
        let route = self.route()?;
        let via_proxy = matches!(route, Route::Http { .. });
        let (host, port, tunnel) = match &route {
            Route::Direct => (target.host.as_str(), target.port, None),
            Route::Http { endpoint, .. } => {
                let authority = self.scope.proxy_authority()?;
                (
                    endpoint.host(),
                    endpoint.port(),
                    target.is_tls().then_some(authority),
                )
            }
        };
        let socket = self.dial(
            host,
            port,
            via_proxy,
            expires.min(deadline(budget.connect_timeout)),
            control,
        )?;
        let guard = control.attach(&socket)?;
        let mut socket = BudgetSocket::new(socket, expires, control).map_err(|_| {
            HttpError::classified(
                HttpErrorKind::Connection,
                "could not configure the HTTP socket",
            )
        })?;
        if let Some(authority) = tunnel {
            connect_tunnel(&mut socket, &authority)?;
        }
        let mut wire = open_wire(target, socket, &self.roots)?;
        let authority = target.authority();
        let request_target = if via_proxy && !target.is_tls() {
            format!("http://{authority}{path}")
        } else {
            path
        };
        let headers = options.header_block(method, &request_target, &authority, body);
        wire.write_all(headers.as_bytes())
            .and_then(|()| wire.write_all(body.unwrap_or_default().as_bytes()))
            .map_err(|_| HttpError::new("could not write the HTTP request"))?;
        let mut reader = BufReader::new(wire);
        let head = read_head(&mut reader)?;
        if via_proxy && !target.is_tls() && head.status == 407 {
            return Err(proxy_authentication(head));
        }
        if (300..400).contains(&head.status) && head.status != 304 {
            return Err(HttpError::redirect(head.location.as_deref()));
        }
        Ok(ResponseStream {
            head,
            reader,
            _guard: guard,
            expires,
        })
    }

    fn dial(
        &self,
        host: &str,
        port: u16,
        via_proxy: bool,
        expires: Instant,
        control: &StreamControl,
    ) -> Result<TcpStream, HttpError> {
        let addresses = self
            .resolve(host, port, expires, control)
            .map_err(|error| {
                if via_proxy && error.kind == HttpErrorKind::Dns {
                    HttpError::classified(
                        HttpErrorKind::ProxyConnection,
                        "could not resolve the configured HTTP proxy",
                    )
                } else {
                    error
                }
            })?;
        if !via_proxy
            && addresses.iter().any(|address| match &self.scope.addresses {
                AddressScope::Configured => {
                    self.scope.target.is_loopback() && !address.ip().to_canonical().is_loopback()
                }
                AddressScope::Loopback => !address.ip().to_canonical().is_loopback(),
                AddressScope::Pinned(expected) => !expected.contains(&address.ip()),
            })
        {
            return Err(HttpError::classified(
                HttpErrorKind::Denied,
                "resolved addresses exceed the approved destination scope",
            ));
        }
        for address in addresses {
            check_exit(Ok(()), expires, control)?;
            let wait = expires.saturating_duration_since(Instant::now());
            if !wait.is_zero()
                && let Ok(socket) = TcpStream::connect_timeout(&address, wait)
            {
                return Ok(socket);
            }
        }
        check_exit(
            Err(if via_proxy {
                HttpError::classified(
                    HttpErrorKind::ProxyConnection,
                    "could not connect to the configured HTTP proxy",
                )
            } else {
                HttpError::classified(
                    HttpErrorKind::Connection,
                    "cannot reach the approved destination",
                )
            }),
            expires,
            control,
        )
    }
}

fn deadline(timeout: Duration) -> Instant {
    Instant::now() + timeout.min(Duration::from_secs(7200))
}

fn check_exit<T>(
    result: Result<T, HttpError>,
    expires: Instant,
    control: &StreamControl,
) -> Result<T, HttpError> {
    if control.is_cancelled() {
        Err(HttpError::classified(
            HttpErrorKind::Cancelled,
            "HTTP request cancelled",
        ))
    } else if Instant::now() >= expires {
        Err(HttpError::classified(
            HttpErrorKind::TimedOut,
            "HTTP request deadline expired",
        ))
    } else {
        result
    }
}

impl Client {
    /// Resolve through the shared bounded resolver.
    ///
    /// A literal address and the reserved `localhost` name never reach a
    /// resolver, so a purely local request produces no DNS traffic. A late answer
    /// that arrives after cancellation or after the deadline is refused here, so
    /// an abandoned request cannot dial.
    fn resolve(
        &self,
        host: &str,
        port: u16,
        expires: Instant,
        control: &StreamControl,
    ) -> Result<Vec<SocketAddr>, HttpError> {
        if let Ok(address) = host.parse::<IpAddr>() {
            return check_exit(Ok(vec![SocketAddr::new(address, port)]), expires, control);
        }
        if host.trim_end_matches('.').eq_ignore_ascii_case("localhost") {
            return check_exit(
                Ok(vec![
                    (Ipv4Addr::LOCALHOST, port).into(),
                    (Ipv6Addr::LOCALHOST, port).into(),
                ]),
                expires,
                control,
            );
        }
        let cancelled = control.clone();
        let lookup = self
            .resolver
            .start(host.to_owned(), port)
            .map_err(|error| HttpError::classified(HttpErrorKind::Dns, error.to_string()))?;
        let addresses = lookup
            .wait(expires, &move || cancelled.is_cancelled())
            .map_err(|error| match error {
                crate::dns::ResolveError::Cancelled => HttpError::classified(
                    HttpErrorKind::Cancelled,
                    "HTTP request cancelled during name resolution",
                ),
                crate::dns::ResolveError::TimedOut => HttpError::classified(
                    HttpErrorKind::TimedOut,
                    "HTTP request deadline expired during name resolution",
                ),
                other => HttpError::classified(HttpErrorKind::Dns, other.to_string()),
            })?;
        check_exit(Ok(addresses), expires, control)
    }
}

fn connect_tunnel(socket: &mut BudgetSocket, authority: &str) -> Result<(), HttpError> {
    write!(
        socket,
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n"
    )
    .map_err(|_| {
        HttpError::classified(
            HttpErrorKind::ProxyConnection,
            "could not open the HTTP proxy tunnel",
        )
    })?;
    // Do not buffer bytes belonging to the TLS tunnel.
    let mut reader = BufReader::with_capacity(1, socket);
    let head = read_head(&mut reader)?;
    if head.status == 407 {
        return Err(proxy_authentication(head));
    }
    if !head.is_success() || matches!(head.framing, Framing::Chunked | Framing::Length(1..)) {
        return Err(HttpError::classified(
            HttpErrorKind::ProxyConnection,
            "the HTTP proxy rejected the tunnel",
        ));
    }
    Ok(())
}

fn proxy_authentication(head: Head) -> HttpError {
    HttpError::classified(
        HttpErrorKind::ProxyAuthentication {
            schemes: head.proxy_auth,
        },
        "the HTTP proxy requires authentication",
    )
}

/// A response whose body has not been read yet.
///
/// The caller decides how to consume it: whole, or line by line while it looks for
/// its own protocol message. Dropping it closes the socket.
pub struct ResponseStream<'a> {
    head: Head,
    reader: BufReader<Wire>,
    _guard: SocketGuard<'a>,
    expires: Instant,
}

impl ResponseStream<'_> {
    /// The status line and headers.
    pub fn head(&self) -> ResponseHead {
        ResponseHead {
            status: self.head.status,
            retry_after_seconds: self.head.retry_after_seconds,
            headers: self.head.headers.clone(),
        }
    }

    pub fn status(&self) -> u16 {
        self.head.status
    }

    pub fn is_success(&self) -> bool {
        self.head.is_success()
    }

    /// Read the whole body, bounded by `limit`.
    pub fn complete(self, limit: usize) -> Result<Response, HttpError> {
        self.complete_observed(limit, |_| {})
    }

    /// Observe decoded bytes before a framing or text decoding error can discard them.
    pub(crate) fn complete_observed(
        mut self,
        limit: usize,
        mut observe: impl FnMut(usize),
    ) -> Result<Response, HttpError> {
        let mut bytes = Vec::new();
        let mut append = |part: &[u8]| {
            observe(part.len());
            bytes.extend_from_slice(part);
            Ok(())
        };
        let outcome = if self.head.is_success() {
            read_body(
                &mut self.reader,
                self.head.framing,
                limit,
                false,
                &mut append,
            )
        } else {
            let _ = read_body(
                &mut self.reader,
                self.head.framing,
                limit.min(ERROR_SAMPLE),
                true,
                &mut append,
            );
            Ok(())
        };
        self.check_completion(outcome)?;
        let body = if self.head.is_success() {
            String::from_utf8(bytes).map_err(|_| HttpError::new("invalid UTF-8 response"))?
        } else {
            String::from_utf8_lossy(&bytes).into_owned()
        };
        Ok(Response {
            status: self.head.status,
            body,
            retry_after_seconds: self.head.retry_after_seconds,
            headers: self.head.headers.clone(),
        })
    }

    /// Deliver body lines until the callback stops or the body ends.
    ///
    /// An unsuccessful response is collected as a bounded notice instead, so an
    /// error body is never streamed as if it were protocol output.
    pub fn for_each_line(
        &mut self,
        limit: usize,
        on_line: &mut dyn FnMut(&str) -> Result<LineAction, HttpError>,
    ) -> Result<(), HttpError> {
        self.for_each_line_observed(limit, &mut |_| {}, on_line)
    }

    pub(crate) fn for_each_line_observed(
        &mut self,
        limit: usize,
        observe: &mut dyn FnMut(usize),
        on_line: &mut dyn FnMut(&str) -> Result<LineAction, HttpError>,
    ) -> Result<(), HttpError> {
        if !self.head.is_success() {
            return Err(HttpError::new(format!(
                "the server answered HTTP {}",
                self.head.status
            )));
        }
        stream_lines(&mut self.reader, self.head.framing, limit, observe, on_line).map(|_| ())
    }

    /// Deliver the body as raw bytes, in blocks, until the callback stops or the
    /// body ends.
    ///
    /// Used by a download sink: the bytes are written as they arrive, so a large
    /// artifact never has to fit in memory at once.
    pub fn for_each_chunk(
        &mut self,
        limit: usize,
        on_chunk: &mut dyn FnMut(&[u8]) -> Result<LineAction, HttpError>,
    ) -> Result<(), HttpError> {
        if !self.head.is_success() {
            return Err(HttpError::new(format!(
                "the server answered HTTP {}",
                self.head.status
            )));
        }
        let stopped = std::cell::Cell::new(false);
        let outcome = read_body(
            &mut self.reader,
            self.head.framing,
            limit,
            false,
            &mut |part| {
                if on_chunk(part)? == LineAction::Stop {
                    stopped.set(true);
                    return Err(super::over_limit());
                }
                Ok(())
            },
        );
        match (outcome, stopped.get()) {
            (Ok(()), _) => Ok(()),
            (Err(_), true) => Ok(()),
            (Err(error), false) => Err(error),
        }
    }

    pub(crate) fn check_completion<T>(&self, result: Result<T, HttpError>) -> Result<T, HttpError> {
        check_exit(result, self.expires, self._guard.0)
    }

    /// Deliver body lines into a caller that reads text.
    fn lines(mut self, limit: usize, on_line: &mut dyn FnMut(&str)) -> Result<(), HttpError> {
        if self.head.is_success() {
            return stream_lines(
                &mut self.reader,
                self.head.framing,
                limit,
                &mut |_| {},
                &mut |line| {
                    on_line(line);
                    Ok(LineAction::Continue)
                },
            )
            .map(|_| ());
        }
        let response = self.complete(ERROR_SAMPLE.min(limit))?;
        Err(HttpError::with_notice(response))
    }
}

#[cfg(test)]
mod proxy_tests;
