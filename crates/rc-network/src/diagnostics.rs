//! Typed network diagnostics for the proxy wizard and every other caller that has
//! to explain a network problem (Phase 29.2 / 37.1).
//!
//! A diagnostic answers three questions in one object:
//!
//! * **What happened** — a typed [`DiagnosticKind`], never a raw platform string.
//! * **What to do next** — a [`Corrective`] action the interface can offer, because
//!   "connection refused" is not useful to someone who does not know what a proxy
//!   hop is.
//! * **What was tried** — a bounded list of [`Attempt`] steps, so the report can
//!   show the order of events without exposing keys, cookies or proxy challenges.
//!
//! Two rules keep this module honest:
//!
//! * **A diagnostic never changes anything.** It reads settings, opens the
//!   connection the user asked it to test, and reports. Applying a configuration
//!   is the wizard's separate, reviewed step.
//! * **An open port is not a working proxy.** [`Probe`] reports the TCP result
//!   separately from the HTTP exchange, and only a completed exchange through the
//!   proxy is reported as verified.

use crate::egress::address::Zone;
use crate::egress::destination::{DestinationError, LogicalDestination};
use crate::http::{
    AddressScope, Budget, Client, HttpError, HttpErrorKind, ProxyAuthScheme, ProxySettings, Scope,
    StreamControl, Target, TlsFailure,
};
use crate::proxy::{self, Environment, ProxyError, ProxySource, Route};
use rc_core::network::ProxyEndpoint;
use std::net::TcpStream;
use std::time::{Duration, Instant};

/// The ports a wizard may try, in order, when the user named a host but no port.
///
/// These are the conventional HTTP proxy ports. The list is short on purpose: this
/// is a convenience for one explicitly named host, never a scan.
pub const DEFAULT_PROXY_PORTS: [u16; 3] = [3128, 3129, 8080];

/// Largest response body a probe accepts before it declares the answer unusable.
const PROBE_BODY: usize = 64 * 1024;

/// What a diagnostic concluded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiagnosticKind {
    /// The saved or typed configuration cannot be used at all.
    InvalidConfiguration(ProxyError),
    /// The operating system asked for PAC or WPAD resolution, which is not
    /// supported because it executes remote configuration.
    SystemAutoProxyUnsupported,
    /// The system proxy settings could not be read.
    SystemUnavailable,
    /// A configured proxy is required but the request would go direct, or the
    /// environment demands a different proxy.
    PolicyRefused(ProxyError),
    /// The proxy or destination name did not resolve.
    Unresolved,
    /// The TCP connection was refused, timed out or unreachable.
    NoConnection,
    /// The TCP port is open but the peer does not behave like the expected
    /// protocol.
    ProtocolMismatch,
    /// The proxy demanded credentials.
    ProxyAuthenticationRequired { mechanisms: Vec<ProxyAuthScheme> },
    /// The proxy offered an authentication mechanism that is not supported.
    UnsupportedAuthentication { mechanisms: Vec<ProxyAuthScheme> },
    /// The certificate chain was not trusted.
    TlsTrust,
    /// The certificate is valid but names a different host.
    TlsName,
    /// TLS failed for another reason, or is unavailable here.
    TlsUnavailable(TlsFailure),
    /// The proxy worked, but the destination answered unusably.
    DestinationFailure {
        status: Option<u16>,
        redirect: Option<String>,
    },
    /// The exchange did not finish inside its deadline.
    Timeout,
    /// The caller cancelled.
    Cancelled,
    /// Communication was verified end to end.
    Verified { status: u16 },
}

impl DiagnosticKind {
    /// Stable machine-readable code for logs, tests and the help system.
    pub fn code(&self) -> &'static str {
        match self {
            DiagnosticKind::InvalidConfiguration(_) => "net.invalid_configuration",
            DiagnosticKind::SystemAutoProxyUnsupported => "net.system_auto_proxy",
            DiagnosticKind::SystemUnavailable => "net.system_unavailable",
            DiagnosticKind::PolicyRefused(_) => "net.policy_refused",
            DiagnosticKind::Unresolved => "net.dns",
            DiagnosticKind::NoConnection => "net.connection",
            DiagnosticKind::ProtocolMismatch => "net.protocol",
            DiagnosticKind::ProxyAuthenticationRequired { .. } => "net.proxy_auth_required",
            DiagnosticKind::UnsupportedAuthentication { .. } => "net.proxy_auth_unsupported",
            DiagnosticKind::TlsTrust => "net.tls_trust",
            DiagnosticKind::TlsName => "net.tls_name",
            DiagnosticKind::TlsUnavailable(_) => "net.tls",
            DiagnosticKind::DestinationFailure { .. } => "net.destination",
            DiagnosticKind::Timeout => "net.timeout",
            DiagnosticKind::Cancelled => "net.cancelled",
            DiagnosticKind::Verified { .. } => "net.verified",
        }
    }

    /// True when the connection was proven to work end to end.
    pub fn is_verified(&self) -> bool {
        matches!(self, DiagnosticKind::Verified { .. })
    }
}

/// One step that was tried, for the report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Reading and validating the configuration.
    Configuration,
    /// Choosing the physical route (direct or through a proxy).
    Route,
    /// Opening a TCP connection.
    Connect,
    /// Exchanging an HTTP request.
    Exchange,
}

impl Step {
    pub fn code(self) -> &'static str {
        match self {
            Step::Configuration => "step.configuration",
            Step::Route => "step.route",
            Step::Connect => "step.connect",
            Step::Exchange => "step.exchange",
        }
    }
}

/// One attempted step and its outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub step: Step,
    /// What was attempted, without secrets (`127.0.0.1:3128`, `CONNECT example.test:443`).
    pub detail: String,
    pub ok: bool,
    /// Typed outcome code when the step failed.
    pub outcome: Option<&'static str>,
}

/// What the interface can offer to fix a problem.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Corrective {
    /// Open the proxy settings page.
    OpenProxySettings,
    /// Ask for the proxy address again.
    EnterProxyAddress,
    /// The user must type credentials for this exact proxy.
    ProvideCredentials {
        endpoint: String,
        mechanisms: Vec<ProxyAuthScheme>,
    },
    /// The mechanism the proxy demands is not implemented here.
    UnsupportedMechanism { mechanisms: Vec<ProxyAuthScheme> },
    /// An enterprise root has to be trusted for this destination.
    TrustCertificate,
    /// Use the address the certificate actually names.
    CorrectHostName { host: String },
    /// Approve this destination explicitly instead of following a redirect.
    AuthorizeRedirect { location: String },
    /// Choose a destination that answers.
    ChangeDestination,
    /// Retry later, optionally after the server's delay.
    RetryLater { after_seconds: Option<u64> },
    /// Turn off a proxy that is not needed.
    UseDirectConnection,
    /// Nothing this application can do; the environment has to change.
    ContactAdministrator,
    /// Cancel is the only remaining option because the caller stopped it.
    Stop,
}

impl Corrective {
    pub fn code(&self) -> &'static str {
        match self {
            Corrective::OpenProxySettings => "fix.open_proxy_settings",
            Corrective::EnterProxyAddress => "fix.enter_address",
            Corrective::ProvideCredentials { .. } => "fix.credentials",
            Corrective::UnsupportedMechanism { .. } => "fix.unsupported_mechanism",
            Corrective::TrustCertificate => "fix.trust_certificate",
            Corrective::CorrectHostName { .. } => "fix.host_name",
            Corrective::AuthorizeRedirect { .. } => "fix.authorize_redirect",
            Corrective::ChangeDestination => "fix.change_destination",
            Corrective::RetryLater { .. } => "fix.retry",
            Corrective::UseDirectConnection => "fix.direct",
            Corrective::ContactAdministrator => "fix.administrator",
            Corrective::Stop => "fix.stop",
        }
    }
}

/// The full result of a diagnostic run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub kind: DiagnosticKind,
    /// One sentence for a person, with no protocol jargon where it can be avoided.
    pub summary: String,
    /// The next step, when one exists.
    pub corrective: Option<Corrective>,
    /// Whether the proxy hop itself was proven to work.
    pub proxy_verified: bool,
    /// Steps that were tried, in order.
    pub attempts: Vec<Attempt>,
}

impl Diagnostic {
    /// A successful verification.
    pub fn verified(status: u16, summary: impl Into<String>) -> Diagnostic {
        Diagnostic {
            kind: DiagnosticKind::Verified { status },
            summary: summary.into(),
            corrective: None,
            proxy_verified: true,
            attempts: Vec::new(),
        }
    }

    /// Build a diagnostic from its parts, for callers and fixtures that classify
    /// an outcome themselves.
    pub fn new(
        kind: DiagnosticKind,
        summary: impl Into<String>,
        corrective: Option<Corrective>,
    ) -> Self {
        Diagnostic {
            kind,
            summary: summary.into(),
            corrective,
            proxy_verified: false,
            attempts: Vec::new(),
        }
    }

    fn with_proxy_verified(mut self, verified: bool) -> Self {
        self.proxy_verified = verified;
        self
    }

    /// Describe a verified exchange.
    fn with_summary_status(
        mut self,
        status: u16,
        via_proxy: bool,
        host: &str,
        port: u16,
    ) -> Diagnostic {
        self.kind = DiagnosticKind::Verified { status };
        self.summary = if via_proxy {
            format!("The {host}:{port} proxy answered with HTTP {status}.")
        } else {
            format!("The destination answered with HTTP {status}.")
        };
        self.proxy_verified = true;
        self
    }

    /// Adopt the kind, summary and action of a failure while keeping this report.
    fn merge(mut self, failure: Diagnostic) -> Diagnostic {
        self.kind = failure.kind;
        self.summary = failure.summary;
        self.corrective = failure.corrective;
        self
    }

    /// Record one attempted step.
    fn step(
        mut self,
        step: Step,
        detail: impl Into<String>,
        ok: bool,
        outcome: Option<&'static str>,
    ) -> Self {
        self.attempts.push(Attempt {
            step,
            detail: detail.into(),
            ok,
            outcome,
        });
        self
    }

    pub fn code(&self) -> &'static str {
        self.kind.code()
    }

    /// True when the connection works end to end.
    pub fn is_verified(&self) -> bool {
        self.kind.is_verified()
    }
}

/// The effective proxy configuration, in the words the settings page needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveConfiguration {
    /// Which of the saved modes is in force.
    pub source: ProxySource,
    /// The endpoint actually used, when a proxy is used.
    pub endpoint: Option<ProxyEndpoint>,
    /// Whether this destination goes direct.
    pub direct: bool,
    /// One sentence explaining the precedence that produced this result.
    pub explanation: String,
    /// Restrictions that apply regardless of the mode.
    pub restrictions: Vec<String>,
    /// True when the mode could not be resolved and the reason is known.
    pub diagnostic: Option<Diagnostic>,
}

/// Explain what the saved settings do for one destination.
///
/// The explanation is derived from the same [`proxy::resolve`] call the transport
/// uses, so the settings page cannot describe a route the transport would not take.
fn resolve_proxy(
    settings: &ProxySettings,
    environment: &Environment,
    target: &Target,
) -> Result<proxy::Route, proxy::ProxyError> {
    #[cfg(test)]
    {
        proxy::resolve_with_report(
            settings,
            environment,
            target,
            target.is_loopback(),
            &proxy::SystemProxyReport::none(),
        )
    }
    #[cfg(not(test))]
    {
        proxy::resolve(settings, environment, target, target.is_loopback())
    }
}

pub fn explain(
    settings: &ProxySettings,
    environment: &Environment,
    destination: &LogicalDestination,
) -> EffectiveConfiguration {
    let target = Target::parse(&destination.origin());
    let restrictions = match settings {
        ProxySettings::System => vec![
            "system settings take precedence over the environment".to_string(),
            "local traffic never uses the proxy".to_string(),
        ],
        ProxySettings::Environment => vec![
            "the HTTP_PROXY, HTTPS_PROXY and NO_PROXY environment values decide".to_string(),
            "local traffic never uses the proxy".to_string(),
        ],
        ProxySettings::Manual { .. } => vec![
            "a conflicting environment proxy is refused rather than silently replaced".to_string(),
            "local traffic never uses the proxy".to_string(),
        ],
        ProxySettings::Direct => vec![
            "an environment proxy refuses a direct connection instead of bypassing it".to_string(),
        ],
    };
    let Ok(target) = target else {
        return EffectiveConfiguration {
            source: source_for(settings),
            endpoint: None,
            direct: false,
            explanation: "this destination cannot be resolved into a route".to_string(),
            restrictions,
            diagnostic: Some(Diagnostic::new(
                DiagnosticKind::DestinationFailure {
                    status: None,
                    redirect: None,
                },
                "The destination is not a valid address.",
                Some(Corrective::EnterProxyAddress),
            )),
        };
    };
    match resolve_proxy(settings, environment, &target) {
        Ok(Route::Direct) => EffectiveConfiguration {
            source: source_for(settings),
            endpoint: None,
            direct: true,
            explanation: direct_explanation(settings),
            restrictions,
            diagnostic: None,
        },
        Ok(Route::Http { endpoint, source }) => EffectiveConfiguration {
            source,
            endpoint: Some(endpoint),
            direct: false,
            explanation: match source {
                ProxySource::System => {
                    "the operating system's static proxy settings apply".to_string()
                }
                ProxySource::Environment => {
                    "the proxy environment values apply to this destination".to_string()
                }
                ProxySource::Manual => {
                    "the proxy configured in RCommander applies to this destination".to_string()
                }
            },
            restrictions,
            diagnostic: None,
        },
        Err(error) => EffectiveConfiguration {
            source: source_for(settings),
            endpoint: None,
            direct: false,
            explanation: format!("the settings cannot be used: {error}"),
            restrictions,
            diagnostic: Some(diagnostic_for_proxy_error(error)),
        },
    }
}

fn source_for(settings: &ProxySettings) -> ProxySource {
    match settings {
        ProxySettings::System => ProxySource::System,
        ProxySettings::Environment => ProxySource::Environment,
        ProxySettings::Manual { .. } => ProxySource::Manual,
        // `Direct` has no source of its own; it is the absence of a hop.
        ProxySettings::Direct => ProxySource::Manual,
    }
}

fn direct_explanation(settings: &ProxySettings) -> String {
    match settings {
        ProxySettings::System => {
            "the system reports no proxy for this destination, so it goes direct".to_string()
        }
        ProxySettings::Environment => {
            "no proxy environment value applies to this destination".to_string()
        }
        ProxySettings::Manual { bypass, .. } if !bypass.trim().is_empty() => {
            "the bypass list matches this destination, so it goes direct".to_string()
        }
        ProxySettings::Manual { .. } => "the proxy is disabled for this destination".to_string(),
        ProxySettings::Direct => "proxy use is turned off in RCommander".to_string(),
    }
}

/// Map a proxy resolution failure to an actionable diagnostic.
pub fn diagnostic_for_proxy_error(error: ProxyError) -> Diagnostic {
    match error {
        ProxyError::InvalidEndpoint | ProxyError::InvalidBypass => Diagnostic::new(
            DiagnosticKind::InvalidConfiguration(error),
            "The proxy address or bypass rule is not valid.",
            Some(Corrective::EnterProxyAddress),
        ),
        ProxyError::SystemAutoProxyUnsupported => Diagnostic::new(
            DiagnosticKind::SystemAutoProxyUnsupported,
            "This system asks for automatic proxy discovery, which RCommander does not run.",
            Some(Corrective::OpenProxySettings),
        ),
        ProxyError::SystemUnavailable => Diagnostic::new(
            DiagnosticKind::SystemUnavailable,
            "The system proxy settings could not be read.",
            Some(Corrective::OpenProxySettings),
        ),
        ProxyError::DirectDenied | ProxyError::LocalProxyDenied | ProxyError::OverrideDenied => {
            Diagnostic::new(
                DiagnosticKind::PolicyRefused(error),
                "The saved settings do not allow this connection.",
                Some(Corrective::OpenProxySettings),
            )
        }
    }
}

/// Map a transport failure to an actionable diagnostic.
///
/// `via_proxy` decides how an ambiguous protocol failure is reported: through a
/// proxy a broken answer is most likely the proxy, otherwise it is the server.
pub fn diagnostic_for_transport(error: &HttpError, via_proxy: bool) -> Diagnostic {
    match &error.kind {
        HttpErrorKind::ProxyConfiguration(reason) => diagnostic_for_proxy_error(*reason),
        HttpErrorKind::Dns => Diagnostic::new(
            DiagnosticKind::Unresolved,
            if via_proxy {
                "The proxy address could not be resolved."
            } else {
                "The destination address could not be resolved."
            },
            Some(Corrective::EnterProxyAddress),
        ),
        HttpErrorKind::Connection => Diagnostic::new(
            DiagnosticKind::NoConnection,
            if via_proxy {
                "Nothing answered at the proxy address."
            } else {
                "Nothing answered at the destination."
            },
            Some(if via_proxy {
                Corrective::EnterProxyAddress
            } else {
                Corrective::ChangeDestination
            }),
        ),
        HttpErrorKind::ProxyConnection => Diagnostic::new(
            DiagnosticKind::NoConnection,
            "The configured proxy could not be reached.",
            Some(Corrective::OpenProxySettings),
        ),
        HttpErrorKind::ProxyAuthentication { schemes } => {
            let schemes = schemes.clone();
            Diagnostic::new(
                DiagnosticKind::ProxyAuthenticationRequired {
                    mechanisms: schemes.clone(),
                },
                "The proxy asks for a sign-in that RCommander does not have.",
                Some(Corrective::ProvideCredentials {
                    endpoint: String::new(),
                    mechanisms: schemes,
                }),
            )
        }
        HttpErrorKind::Tls => match error.tls {
            Some(TlsFailure::Name) => Diagnostic::new(
                DiagnosticKind::TlsName,
                "The server's certificate is valid, but it names a different address.",
                Some(Corrective::CorrectHostName {
                    host: String::new(),
                }),
            ),
            Some(TlsFailure::Trust) => Diagnostic::new(
                DiagnosticKind::TlsTrust,
                "The server's certificate is not trusted by this machine.",
                Some(Corrective::TrustCertificate),
            ),
            other => Diagnostic::new(
                DiagnosticKind::TlsUnavailable(other.unwrap_or(TlsFailure::Handshake)),
                "The secure connection could not be established.",
                Some(Corrective::ContactAdministrator),
            ),
        },
        HttpErrorKind::Redirect => Diagnostic::new(
            DiagnosticKind::DestinationFailure {
                status: None,
                redirect: error.redirect.clone(),
            },
            "The server answered with a redirect.",
            error
                .redirect
                .clone()
                .map(|location| Corrective::AuthorizeRedirect { location })
                .or(Some(Corrective::ChangeDestination)),
        ),
        HttpErrorKind::Protocol => Diagnostic::new(
            DiagnosticKind::ProtocolMismatch,
            if via_proxy {
                "Something answered at the proxy address, but it does not speak HTTP."
            } else {
                "The server's answer could not be understood."
            },
            Some(if via_proxy {
                Corrective::EnterProxyAddress
            } else {
                Corrective::ChangeDestination
            }),
        ),
        HttpErrorKind::Budget => Diagnostic::new(
            DiagnosticKind::DestinationFailure {
                status: error.notice.as_ref().map(|notice| notice.status),
                redirect: None,
            },
            "The destination sent more data than a connectivity test accepts.",
            Some(Corrective::ChangeDestination),
        ),
        HttpErrorKind::TimedOut => Diagnostic::new(
            DiagnosticKind::Timeout,
            "The connection did not finish in time.",
            Some(Corrective::RetryLater {
                after_seconds: None,
            }),
        ),
        HttpErrorKind::Cancelled => Diagnostic::new(
            DiagnosticKind::Cancelled,
            "The test was cancelled.",
            Some(Corrective::Stop),
        ),
        HttpErrorKind::Denied => Diagnostic::new(
            DiagnosticKind::PolicyRefused(ProxyError::DirectDenied),
            "This destination is outside what the current policy allows.",
            Some(Corrective::OpenProxySettings),
        ),
    }
}

/// Which proxy the caller wants tested.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CandidateProxy {
    /// Use the saved settings.
    Configured,
    /// Connect directly, ignoring any configured proxy.
    Direct,
    /// Test this exact endpoint, whatever is saved.
    Endpoint(ProxyEndpoint),
}

/// One explicitly authorized connectivity test.
///
/// Constructing a probe states the two things the user approved: which proxy to
/// try and which single destination to reach through it. The probe never derives
/// extra ports, hosts or addresses from that permission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probe {
    proxy: CandidateProxy,
    destination: LogicalDestination,
    timeout: Duration,
}

impl Probe {
    /// Build a probe for `url` through `proxy`.
    pub fn new(proxy: CandidateProxy, url: &str) -> Result<Self, DestinationError> {
        Ok(Probe {
            proxy,
            destination: LogicalDestination::parse(url)?,
            timeout: Duration::from_secs(8),
        })
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn proxy(&self) -> &CandidateProxy {
        &self.proxy
    }

    pub fn destination(&self) -> &LogicalDestination {
        &self.destination
    }

    /// Run the probe: route, connect, exchange.
    ///
    /// The TCP result is reported separately, so an open port is never mistaken for
    /// a working proxy.
    pub fn run(&self, environment: &Environment, control: &StreamControl) -> Diagnostic {
        let settings = match &self.proxy {
            CandidateProxy::Configured => ProxySettings::System,
            CandidateProxy::Direct => ProxySettings::Direct,
            CandidateProxy::Endpoint(endpoint) => ProxySettings::Manual {
                endpoint: endpoint.clone(),
                bypass: String::new(),
            },
        };
        let route = match &self.proxy {
            CandidateProxy::Configured => match self.settings_route(environment, control) {
                Ok(route) => route,
                Err(diagnostic) => return *diagnostic,
            },
            _ => match self.route_for(&settings, environment) {
                Ok(route) => route,
                Err(diagnostic) => return *diagnostic,
            },
        };
        let via_proxy = matches!(route, Route::Http { .. });
        let (host, port) = match &route {
            Route::Direct => (self.destination.host().as_str(), self.destination.port()),
            Route::Http { endpoint, .. } => (endpoint.host().to_string(), endpoint.port()),
        };

        // Step 1: is the port open at all? An enterprise proxy is often firewalled
        // long before it speaks protocol, and the user needs to know which.
        let connected = match tcp_probe(&host, port, self.timeout, control) {
            Ok(()) => Diagnostic::verified(0, "").with_proxy_verified(false),
            Err(diagnostic) => return *diagnostic,
        }
        .step(Step::Connect, format!("{host}:{port}"), true, None);

        // Step 2: the real exchange through the resolved route.
        match self.exchange(&settings, via_proxy, control) {
            Ok(response) => {
                let status = response.status;
                let detail = format!("{} {host}", self.destination.normalized());
                connected
                    .step(Step::Exchange, detail, true, None)
                    .with_summary_status(status, via_proxy, &host, port)
            }
            Err(DiagnosticFailure {
                diagnostic: failure,
                proxy_verified,
            }) => {
                let code = failure.kind.code();
                let detail = format!("{} {host}", self.destination.normalized());
                connected
                    .step(Step::Exchange, detail, false, Some(code))
                    .merge(*failure)
                    .with_proxy_verified(proxy_verified)
            }
        }
    }

    /// Resolve the saved configuration, reporting the reason when it cannot be used.
    fn settings_route(
        &self,
        environment: &Environment,
        control: &StreamControl,
    ) -> Result<Route, Box<Diagnostic>> {
        // `Configured` means "whatever is saved"; the caller passes either a system
        // or environment probe, so resolve both and prefer a working hop.
        let _ = control;
        let target = self.target();
        resolve_proxy(&ProxySettings::System, environment, &target)
            .or_else(|_| resolve_proxy(&ProxySettings::Environment, environment, &target))
            .map_err(|error| Box::new(diagnostic_for_proxy_error(error)))
    }

    fn route_for(
        &self,
        settings: &ProxySettings,
        environment: &Environment,
    ) -> Result<Route, Box<Diagnostic>> {
        let target = self.target();
        resolve_proxy(settings, environment, &target)
            .map_err(|error| Box::new(diagnostic_for_proxy_error(error)))
    }

    fn target(&self) -> Target {
        Target::parse(&self.destination.origin())
            .unwrap_or_else(|_| Target::parse("http://127.0.0.1").expect("static target parses"))
    }

    fn exchange(
        &self,
        settings: &ProxySettings,
        via_proxy: bool,
        control: &StreamControl,
    ) -> Result<crate::http::Response, DiagnosticFailure> {
        let target = self.target();
        let addresses = if target.is_loopback() {
            AddressScope::Loopback
        } else if via_proxy {
            // A configured proxy resolves the destination name itself; this probe
            // only proves the hop, and never pins a name it cannot verify.
            AddressScope::Configured
        } else {
            AddressScope::Configured
        };
        let scope =
            Scope::authorize(target, addresses, |_| true).map_err(|error| DiagnosticFailure {
                diagnostic: Box::new(diagnostic_for_transport(&error, via_proxy)),
                proxy_verified: false,
            })?;
        let budget = Budget {
            timeout: self.timeout,
            connect_timeout: self.timeout.min(Duration::from_secs(5)),
            request_bytes: 4096,
            response_bytes: PROBE_BODY,
            phase_timeouts: Default::default(),
        };
        let client = Client::new(scope, settings.clone());
        match client.get(&self.destination.request_target(), budget, control) {
            Ok(response) if (200..400).contains(&response.status) => Ok(response),
            Ok(response) => Err(DiagnosticFailure {
                diagnostic: Box::new(Diagnostic::new(
                    DiagnosticKind::DestinationFailure {
                        status: Some(response.status),
                        redirect: None,
                    },
                    format!(
                        "The connection works, but the destination answered HTTP {}.",
                        response.status
                    ),
                    Some(Corrective::ChangeDestination),
                )),
                // The proxy hop answered; only the destination is unhappy.
                proxy_verified: true,
            }),
            Err(error) => Err(DiagnosticFailure {
                diagnostic: Box::new(diagnostic_for_transport(&error, via_proxy)),
                proxy_verified: false,
            }),
        }
    }
}

/// A failed exchange: the diagnostic plus whether the hop itself worked.
struct DiagnosticFailure {
    diagnostic: Box<Diagnostic>,
    proxy_verified: bool,
}

/// Open and immediately close a TCP connection, reporting why it failed.
fn tcp_probe(
    host: &str,
    port: u16,
    timeout: Duration,
    control: &StreamControl,
) -> Result<(), Box<Diagnostic>> {
    if control.is_cancelled() {
        return Err(Box::new(Diagnostic::new(
            DiagnosticKind::Cancelled,
            "The test was cancelled.",
            Some(Corrective::Stop),
        )));
    }
    let deadline = Instant::now() + timeout;
    let addresses = resolve_host(host, port)?;
    let mut failure = None;
    for address in addresses {
        if control.is_cancelled() {
            return Err(Box::new(Diagnostic::new(
                DiagnosticKind::Cancelled,
                "The test was cancelled.",
                Some(Corrective::Stop),
            )));
        }
        let wait = deadline.saturating_duration_since(Instant::now());
        if wait.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(&address, wait) {
            Ok(stream) => {
                let _ = stream.shutdown(std::net::Shutdown::Both);
                return Ok(());
            }
            Err(error) => failure = Some(error),
        }
    }
    let timed_out = Instant::now() >= deadline
        || failure.is_some_and(|error| {
            matches!(
                error.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            )
        });
    Err(Box::new(Diagnostic::new(
        if timed_out {
            DiagnosticKind::Timeout
        } else {
            DiagnosticKind::NoConnection
        },
        if timed_out {
            format!("Nothing answered at {host}:{port} in time.")
        } else {
            format!("Nothing is listening at {host}:{port}.")
        },
        Some(Corrective::EnterProxyAddress),
    )))
}

/// Resolve a probe host without the shared worker pool, because a probe is a
/// single interactive request with its own deadline.
fn resolve_host(host: &str, port: u16) -> Result<Vec<std::net::SocketAddr>, Box<Diagnostic>> {
    use std::net::ToSocketAddrs;
    if let Ok(address) = host.parse::<std::net::IpAddr>() {
        return Ok(vec![std::net::SocketAddr::new(address, port)]);
    }
    match (host, port).to_socket_addrs() {
        Ok(addresses) => {
            let addresses: Vec<std::net::SocketAddr> = addresses.collect();
            if addresses.is_empty() {
                Err(Box::new(Diagnostic::new(
                    DiagnosticKind::Unresolved,
                    format!("{host} did not resolve to an address."),
                    Some(Corrective::EnterProxyAddress),
                )))
            } else {
                Ok(addresses)
            }
        }
        Err(_) => Err(Box::new(Diagnostic::new(
            DiagnosticKind::Unresolved,
            format!("{host} could not be resolved."),
            Some(Corrective::EnterProxyAddress),
        ))),
    }
}

/// The ports to try for a proxy the user named without one.
///
/// An explicit port is respected exactly; a configured port is used as it is;
/// otherwise the three conventional ports are offered in order.
pub fn candidate_ports(requested: Option<u16>, configured: Option<u16>) -> Vec<u16> {
    match (requested, configured) {
        (Some(port), _) => vec![port],
        (None, Some(port)) => vec![port],
        (None, None) => DEFAULT_PROXY_PORTS.to_vec(),
    }
}

/// What one port test produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortResult {
    pub port: u16,
    pub diagnostic: Diagnostic,
}

/// Test `host` on the candidate ports in order, stopping at the first verified
/// proxy. Bounded by the port list and by `timeout` per attempt.
pub fn test_ports(
    host: &str,
    ports: &[u16],
    destination: &str,
    timeout: Duration,
    environment: &Environment,
    control: &StreamControl,
) -> Vec<PortResult> {
    let mut results = Vec::new();
    for port in ports {
        if control.is_cancelled() {
            results.push(PortResult {
                port: *port,
                diagnostic: Diagnostic::new(
                    DiagnosticKind::Cancelled,
                    "The test was cancelled.",
                    Some(Corrective::Stop),
                ),
            });
            break;
        }
        let endpoint = match format!("{host}:{port}").try_into() {
            Ok(endpoint) => endpoint,
            Err(_) => {
                results.push(PortResult {
                    port: *port,
                    diagnostic: Diagnostic::new(
                        DiagnosticKind::InvalidConfiguration(ProxyError::InvalidEndpoint),
                        "That proxy address is not valid.",
                        Some(Corrective::EnterProxyAddress),
                    ),
                });
                continue;
            }
        };
        let diagnostic = match Probe::new(CandidateProxy::Endpoint(endpoint), destination) {
            Ok(probe) => probe.with_timeout(timeout).run(environment, control),
            Err(error) => Diagnostic::new(
                DiagnosticKind::DestinationFailure {
                    status: None,
                    redirect: None,
                },
                format!("The test destination is not valid: {error}"),
                Some(Corrective::ChangeDestination),
            ),
        };
        let verified = diagnostic.is_verified();
        results.push(PortResult {
            port: *port,
            diagnostic,
        });
        if verified {
            break;
        }
    }
    results
}

/// The zone a probe destination would use, for the caller's own authorization
/// record. Exposed so a wizard can show the user what it is about to touch.
pub fn zones_for(destination: &LogicalDestination) -> Vec<Zone> {
    match destination.host() {
        crate::egress::destination::Host::Address(address) => {
            crate::egress::address::zone_of(*address)
                .into_iter()
                .collect()
        }
        crate::egress::destination::Host::Name(name) if destination.host().is_localhost() => {
            let _ = name;
            vec![Zone::Loopback]
        }
        crate::egress::destination::Host::Name(_) => {
            // A name's zone is decided by its resolution, which this function does
            // not perform; the caller must resolve before it can claim one.
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::ProxyAuthScheme;

    fn endpoint(text: &str) -> ProxyEndpoint {
        text.to_string().try_into().unwrap()
    }

    #[test]
    fn candidate_ports_never_widen_an_explicit_choice() {
        assert_eq!(candidate_ports(Some(8181), None), vec![8181]);
        assert_eq!(candidate_ports(Some(8181), Some(3128)), vec![8181]);
        assert_eq!(candidate_ports(None, Some(3128)), vec![3128]);
        assert_eq!(candidate_ports(None, None), DEFAULT_PROXY_PORTS.to_vec());
    }

    #[test]
    fn invalid_configuration_is_reported_with_a_corrective_action() {
        let diagnostic = diagnostic_for_proxy_error(ProxyError::InvalidBypass);
        assert_eq!(diagnostic.code(), "net.invalid_configuration");
        assert_eq!(diagnostic.corrective, Some(Corrective::EnterProxyAddress));
        let auto = diagnostic_for_proxy_error(ProxyError::SystemAutoProxyUnsupported);
        assert_eq!(auto.code(), "net.system_auto_proxy");
        let denied = diagnostic_for_proxy_error(ProxyError::OverrideDenied);
        assert_eq!(denied.code(), "net.policy_refused");
    }

    #[test]
    fn transport_failures_map_to_distinct_actions() {
        let dns = HttpError::classified(HttpErrorKind::Dns, "no answer");
        let diagnostic = diagnostic_for_transport(&dns, false);
        assert_eq!(diagnostic.code(), "net.dns");
        assert_eq!(diagnostic.corrective, Some(Corrective::EnterProxyAddress));

        let refused = HttpError::classified(HttpErrorKind::Connection, "refused");
        assert_eq!(
            diagnostic_for_transport(&refused, true).code(),
            "net.connection"
        );

        let mut proxy_auth = HttpError::classified(
            HttpErrorKind::ProxyAuthentication {
                schemes: vec![ProxyAuthScheme::Ntlm],
            },
            "challenge",
        );
        proxy_auth.notice = None;
        let diagnostic = diagnostic_for_transport(&proxy_auth, true);
        assert_eq!(diagnostic.code(), "net.proxy_auth_required");
        assert!(matches!(
            diagnostic.corrective,
            Some(Corrective::ProvideCredentials { .. })
        ));

        let mut tls = HttpError::classified(HttpErrorKind::Tls, "tls");
        tls.tls = Some(TlsFailure::Name);
        assert_eq!(diagnostic_for_transport(&tls, false).code(), "net.tls_name");
        tls.tls = Some(TlsFailure::Trust);
        assert_eq!(
            diagnostic_for_transport(&tls, false).code(),
            "net.tls_trust"
        );

        let mut redirect = HttpError::classified(HttpErrorKind::Redirect, "redirect");
        redirect.redirect = Some("https://other.test/".to_string());
        let diagnostic = diagnostic_for_transport(&redirect, false);
        assert_eq!(diagnostic.code(), "net.destination");
        assert!(matches!(
            diagnostic.corrective,
            Some(Corrective::AuthorizeRedirect { .. })
        ));

        let timed_out = HttpError::classified(HttpErrorKind::TimedOut, "timeout");
        assert_eq!(
            diagnostic_for_transport(&timed_out, false).code(),
            "net.timeout"
        );
        let cancelled = HttpError::classified(HttpErrorKind::Cancelled, "cancelled");
        assert_eq!(
            diagnostic_for_transport(&cancelled, false).code(),
            "net.cancelled"
        );
    }

    #[test]
    fn the_effective_configuration_explains_precedence() {
        // The destination is HTTPS, so the HTTPS environment value is the one that
        // would apply; a proxy environment value for another scheme is not a conflict.
        let environment = Environment::new(None, Some("env-proxy.test:3128".into()), String::new());
        let destination = LogicalDestination::parse("https://example.test/page").unwrap();

        let manual = ProxySettings::manual("manual-proxy.test:8080", "").unwrap();
        let effective = explain(&manual, &environment, &destination);
        assert_eq!(effective.source, ProxySource::Manual);
        assert!(!effective.direct);
        // A conflicting environment proxy is refused, not silently replaced.
        assert!(effective.diagnostic.is_some());
        assert_eq!(
            effective.diagnostic.as_ref().map(Diagnostic::code),
            Some("net.policy_refused")
        );

        let environment_mode = ProxySettings::Environment;
        let effective = explain(&environment_mode, &environment, &destination);
        assert_eq!(effective.source, ProxySource::Environment);
        assert_eq!(
            effective.endpoint.as_ref().map(|endpoint| endpoint.host()),
            Some("env-proxy.test")
        );
        assert!(effective.explanation.contains("environment"));

        let direct = ProxySettings::Direct;
        let effective = explain(&direct, &Environment::default(), &destination);
        assert!(effective.direct);
        assert!(effective.explanation.contains("turned off"));
        assert_eq!(effective.restrictions.len(), 1);
    }

    #[test]
    fn local_traffic_never_uses_the_proxy_in_the_explanation() {
        let environment = Environment::new(Some("env-proxy.test:3128".into()), None, String::new());
        let local = LogicalDestination::parse("http://127.0.0.1:11434/api/tags").unwrap();
        let effective = explain(&ProxySettings::System, &environment, &local);
        assert!(effective.direct, "{effective:?}");
        assert!(effective.explanation.contains("no proxy"));
    }

    #[test]
    fn statistics_come_from_the_same_resolution_the_transport_uses() {
        // The explanation for a bypassed destination matches `proxy::resolve`.
        let bypassed = ProxySettings::manual("manual-proxy.test:8080", "example.test").unwrap();
        let destination = LogicalDestination::parse("https://example.test/x").unwrap();
        let effective = explain(&bypassed, &Environment::default(), &destination);
        assert!(effective.direct);
        assert!(effective.explanation.contains("bypass"));
    }

    #[test]
    fn a_probe_refuses_an_invalid_destination() {
        assert!(Probe::new(CandidateProxy::Direct, "not a url").is_err());
        assert!(Probe::new(CandidateProxy::Direct, "ftp://example.test/").is_err());
    }

    #[test]
    fn an_open_port_that_is_not_a_proxy_is_not_verified() {
        // A listener that accepts and then answers with nonsense.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for mut stream in listener.incoming().take(2).flatten() {
                let mut buffer = [0_u8; 1024];
                let _ = stream.read(&mut buffer);
                let _ = stream.write_all(b"not http at all\r\n\r\n");
            }
        });
        let probe = Probe::new(
            CandidateProxy::Endpoint(endpoint(&format!("127.0.0.1:{port}"))),
            "http://example.test/page",
        )
        .unwrap()
        .with_timeout(Duration::from_secs(3));
        let diagnostic = probe.run(&Environment::default(), &StreamControl::default());
        assert!(!diagnostic.is_verified(), "{diagnostic:?}");
        assert_eq!(diagnostic.code(), "net.protocol");
        assert!(!diagnostic.proxy_verified);
        // The connect step succeeded, so the report distinguishes the two facts.
        assert!(
            diagnostic
                .attempts
                .iter()
                .any(|attempt| attempt.step == Step::Connect && attempt.ok)
        );
    }

    #[test]
    fn a_probe_to_a_closed_port_reports_a_connection_failure() {
        let reserved = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = reserved.local_addr().unwrap().port();
        drop(reserved);
        let probe = Probe::new(
            CandidateProxy::Endpoint(endpoint(&format!("127.0.0.1:{port}"))),
            "http://example.test/page",
        )
        .unwrap()
        // Windows can take about two seconds to report a refused loopback connection;
        // the bounded probe timeout must be longer than that reporting delay.
        .with_timeout(Duration::from_secs(5));
        let diagnostic = probe.run(&Environment::default(), &StreamControl::default());
        assert_eq!(diagnostic.code(), "net.connection");
        assert_eq!(diagnostic.corrective, Some(Corrective::EnterProxyAddress));
    }

    #[test]
    fn a_cancelled_probe_stops() {
        let control = StreamControl::default();
        control.cancel();
        let probe = Probe::new(CandidateProxy::Direct, "http://127.0.0.1:9/page")
            .unwrap()
            .with_timeout(Duration::from_secs(1));
        let diagnostic = probe.run(&Environment::default(), &control);
        assert_eq!(diagnostic.code(), "net.cancelled");
    }

    #[test]
    fn every_port_is_tested_in_order_until_one_verifies() {
        // Nothing listens on any of these, so all three are reported.
        let results = test_ports(
            "127.0.0.1",
            &[1, 2],
            "http://example.test/page",
            Duration::from_millis(300),
            &Environment::default(),
            &StreamControl::default(),
        );
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].port, 1);
        assert!(!results[0].diagnostic.is_verified());

        // A cancelled control stops before any port is tried.
        let control = StreamControl::default();
        control.cancel();
        let results = test_ports(
            "127.0.0.1",
            &[1, 2, 3],
            "http://example.test/page",
            Duration::from_millis(300),
            &Environment::default(),
            &control,
        );
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].diagnostic.code(), "net.cancelled");
    }

    #[test]
    fn zones_are_only_claimed_when_they_are_known() {
        let literal = LogicalDestination::parse("http://93.184.216.34/").unwrap();
        assert_eq!(zones_for(&literal), vec![Zone::Public]);
        let local = LogicalDestination::parse("http://127.0.0.1:8080/").unwrap();
        assert_eq!(zones_for(&local), vec![Zone::Loopback]);
        let named = LogicalDestination::parse("https://example.test/").unwrap();
        assert!(zones_for(&named).is_empty());
    }
}
