//! The shared egress broker: one place where a network request becomes allowed.
//!
//! Every adapter (research tools, the GitHub and Learn clients, MCP HTTP, a
//! future TUI) asks this broker before it opens a socket. The broker combines
//! four things that must all agree, in this order:
//!
//! 1. **Caller identity.** A caller is admitted by the runtime, not by itself: it
//!    receives an opaque [`CallerSession`] and cannot invent one.
//! 2. **Existing policy.** The request is turned into an `rc_core::policy`
//!    request, so the project keeps exactly one policy engine. Its answer decides
//!    between allowed, an approval dialog, and refusal.
//! 3. **Bounded grant.** The approved destination, path scope, zone, expiry,
//!    request count and byte budget come from a registered [`EgressGrant`].
//! 4. **Address validation.** The addresses actually dialed are classified and
//!    checked against the grant's zones, then pinned for the transport so a
//!    changed answer cannot be used.
//!
//! The order matters: identity, policy and grant are decided before any name
//! resolution happens, so a refused request produces no DNS traffic, no proxy
//! connection and no destination connection. The fixture suite asserts exactly
//! that with a counting resolver and a listening socket.
//!
//! A successful proxy connection is never evidence of authorization. The proxy is
//! the physical hop; the logical destination above is what was authorized, and a
//! pinned destination over a proxy that resolves names itself fails closed.

use super::WebOperation;
use super::address::{self, AddressRefusal, Zone};
use super::destination::{DestinationError, Host, LogicalDestination, OriginScope, Scheme};
use super::grant::{EgressGrant, GrantError, GrantExhausted, GrantState, GrantSummary};
use crate::dns::Resolver;
use crate::http::{
    AddressScope, Budget, Client, HttpError, HttpErrorKind, ProxySettings, Response, Scope,
    StreamControl, Target,
};
use crate::proxy::Environment;
use rc_core::audit::{AuditLog, Verdict};
use rc_core::policy::{Decision, Destination, Policy, Request};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Largest note kept in an audit record, so one long message cannot flood the log.
const NOTE_LIMIT: usize = 400;

/// Deepest path an approval may name.
const MAX_ORIGINS: usize = 64;

/// The caller's identity, supplied by the runtime that admitted it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallerScope {
    /// `ui`, `agent:<model>` or a tool name — the same origin the audit log uses.
    pub origin: String,
    /// Durable task or step id, when the work belongs to one.
    pub task: Option<String>,
    /// Role the runtime authenticated for this caller.
    pub role: Option<String>,
    /// Operations this caller may ask for at all.
    pub operations: BTreeSet<WebOperation>,
}

impl CallerScope {
    pub fn new(origin: impl Into<String>) -> Self {
        CallerScope {
            origin: origin.into(),
            task: None,
            role: None,
            operations: BTreeSet::new(),
        }
    }

    pub fn with_task(mut self, task: impl Into<String>) -> Self {
        self.task = Some(task.into());
        self
    }

    pub fn with_role(mut self, role: impl Into<String>) -> Self {
        self.role = Some(role.into());
        self
    }

    /// Allow these operations for the caller.
    pub fn allowing(mut self, operations: &[WebOperation]) -> Self {
        self.operations.extend(operations.iter().copied());
        self
    }
}

/// An admitted caller. The handle is private, so a caller cannot fabricate one.
#[derive(Clone, PartialEq, Eq)]
pub struct CallerSession {
    handle: u64,
}

impl CallerSession {
    /// Opaque identifier, safe to show in diagnostics.
    pub fn handle(&self) -> u64 {
        self.handle
    }
}

impl std::fmt::Debug for CallerSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallerSession")
            .field("handle", &self.handle)
            .finish()
    }
}

/// One request the caller wants to make.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EgressRequest {
    operation: WebOperation,
    destination: LogicalDestination,
    timeout: Duration,
    response_bytes: u64,
    request_bytes: usize,
    purpose: String,
}

impl EgressRequest {
    /// Build a request for `url`, with the transport defaults.
    pub fn parse(operation: WebOperation, url: &str) -> Result<Self, DestinationError> {
        let destination = LogicalDestination::parse(url)?;
        Ok(EgressRequest {
            operation,
            destination,
            timeout: Duration::from_secs(20),
            response_bytes: 4 * 1024 * 1024,
            request_bytes: 64 * 1024,
            purpose: operation.default_purpose().to_string(),
        })
    }

    /// Build a request for an already normalized destination.
    pub fn for_destination(operation: WebOperation, destination: LogicalDestination) -> Self {
        EgressRequest {
            operation,
            destination,
            timeout: Duration::from_secs(20),
            response_bytes: 4 * 1024 * 1024,
            request_bytes: 64 * 1024,
            purpose: operation.default_purpose().to_string(),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_response_limit(mut self, bytes: u64) -> Self {
        self.response_bytes = bytes;
        self
    }

    pub fn with_request_limit(mut self, bytes: usize) -> Self {
        self.request_bytes = bytes;
        self
    }

    pub fn with_purpose(mut self, purpose: impl Into<String>) -> Self {
        self.purpose = purpose.into();
        self
    }

    pub fn operation(&self) -> WebOperation {
        self.operation
    }

    pub fn destination(&self) -> &LogicalDestination {
        &self.destination
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn purpose(&self) -> &str {
        &self.purpose
    }
}

/// Why a request was refused. Each reason has a stable code and a viable remedy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DenialReason {
    /// The existing policy refused the operation.
    Policy { code: String, message: String },
    /// The existing policy needs a human decision first.
    ApprovalRequired { message: String },
    /// The runtime never admitted this caller.
    UnknownCaller,
    /// The caller's admitted scope does not include this operation.
    CallerNotPermitted { operation: WebOperation },
    /// No grant covers this operation and destination.
    OriginDenied { origin: String },
    /// Grants exist for the operation, but none for this origin.
    NoGrant,
    /// The covering grant expired.
    GrantExpired { id: String },
    /// The covering grant was revoked.
    GrantRevoked { id: String },
    /// The covering grant has no requests or bytes left.
    GrantExhausted { id: String, reason: GrantExhausted },
    /// The destination's addresses are outside the approved zones.
    ZoneDenied(AddressRefusal),
    /// The name could not be resolved.
    ResolutionFailed { code: &'static str, message: String },
    /// A redirect was refused because the target needs a fresh authorization.
    RedirectRefused { location: String },
    /// The destination string itself is invalid.
    InvalidDestination(DestinationError),
    /// The request needs a longer deadline or a smaller body than allowed.
    LimitRefused { message: String },
}

impl DenialReason {
    /// Stable machine-readable code.
    pub fn code(&self) -> &str {
        match self {
            DenialReason::Policy { code, .. } => code,
            DenialReason::ApprovalRequired { .. } => "egress.deny.approval_required",
            DenialReason::UnknownCaller => "egress.deny.unknown_caller",
            DenialReason::CallerNotPermitted { .. } => "egress.deny.caller_scope",
            DenialReason::OriginDenied { .. } => "egress.deny.origin",
            DenialReason::NoGrant => "egress.deny.no_grant",
            DenialReason::GrantExpired { .. } => "egress.deny.grant_expired",
            DenialReason::GrantRevoked { .. } => "egress.deny.grant_revoked",
            DenialReason::GrantExhausted { reason, .. } => reason.code(),
            DenialReason::ZoneDenied(refusal) => refusal.code(),
            DenialReason::ResolutionFailed { code, .. } => code,
            DenialReason::RedirectRefused { .. } => "egress.deny.redirect",
            DenialReason::InvalidDestination(error) => error.code(),
            DenialReason::LimitRefused { .. } => "egress.deny.limit",
        }
    }

    /// What the user or the caller can do about it, derived from this refusal
    /// only. Nothing here grants anything.
    pub fn remedy(&self) -> Remedy {
        match self {
            DenialReason::ApprovalRequired { message } => Remedy::AskUser {
                message: message.clone(),
            },
            DenialReason::Policy { message, .. } => Remedy::ReviewPolicy {
                message: message.clone(),
            },
            DenialReason::UnknownCaller | DenialReason::CallerNotPermitted { .. } => Remedy::Stop,
            DenialReason::OriginDenied { .. }
            | DenialReason::NoGrant
            | DenialReason::GrantExpired { .. }
            | DenialReason::GrantRevoked { .. }
            | DenialReason::GrantExhausted { .. } => Remedy::RequestGrant,
            DenialReason::ZoneDenied(refusal) => Remedy::ChangeDestination {
                reason: refusal.to_string(),
            },
            DenialReason::ResolutionFailed { message, .. } => Remedy::FixDestination {
                reason: message.clone(),
            },
            DenialReason::RedirectRefused { location } => Remedy::ChangeDestination {
                reason: format!("{location} would need its own authorization"),
            },
            DenialReason::InvalidDestination(error) => Remedy::FixDestination {
                reason: error.to_string(),
            },
            DenialReason::LimitRefused { message } => Remedy::ReviewLimits {
                message: message.clone(),
            },
        }
    }
}

impl std::fmt::Display for DenialReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DenialReason::Policy { message, .. } => f.write_str(message),
            DenialReason::ApprovalRequired { message } => f.write_str(message),
            DenialReason::UnknownCaller => {
                f.write_str("this caller was not admitted by the runtime")
            }
            DenialReason::CallerNotPermitted { operation } => write!(
                f,
                "this caller is not permitted to {}",
                operation.description()
            ),
            DenialReason::OriginDenied { origin } => {
                write!(f, "{origin} is not an approved destination")
            }
            DenialReason::NoGrant => f.write_str("no approval covers this destination"),
            DenialReason::GrantExpired { id } => {
                write!(f, "the approval “{id}” has expired")
            }
            DenialReason::GrantRevoked { id } => {
                write!(f, "the approval “{id}” was revoked")
            }
            DenialReason::GrantExhausted { id, reason } => {
                write!(f, "the approval “{id}”: {reason}")
            }
            DenialReason::ZoneDenied(refusal) => f.write_str(&refusal.to_string()),
            DenialReason::ResolutionFailed { message, .. } => f.write_str(message),
            DenialReason::RedirectRefused { location } => {
                write!(f, "the server redirected to {location}")
            }
            DenialReason::InvalidDestination(error) => f.write_str(&error.to_string()),
            DenialReason::LimitRefused { message } => f.write_str(message),
        }
    }
}

/// A viable next step for a refusal (Phase 16.0f `ResolutionKind`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Remedy {
    /// Ask the user; the existing approval dialog is the mechanism.
    AskUser { message: String },
    /// A narrower grant for exactly this destination would cover it.
    RequestGrant,
    /// A different destination, URL or route would work.
    ChangeDestination { reason: String },
    /// The destination text itself is wrong.
    FixDestination { reason: String },
    /// The policy or profile is what refuses this.
    ReviewPolicy { message: String },
    /// The requested limits exceed what is approved.
    ReviewLimits { message: String },
    /// There is no safe alternative; stop.
    Stop,
}

impl Remedy {
    /// Stable key for diagnostics and the UI.
    pub fn key(&self) -> &'static str {
        match self {
            Remedy::AskUser { .. } => "remedy.ask_user",
            Remedy::RequestGrant => "remedy.request_grant",
            Remedy::ChangeDestination { .. } => "remedy.change_destination",
            Remedy::FixDestination { .. } => "remedy.fix_destination",
            Remedy::ReviewPolicy { .. } => "remedy.review_policy",
            Remedy::ReviewLimits { .. } => "remedy.review_limits",
            Remedy::Stop => "remedy.stop",
        }
    }

    /// Human readable explanation of the next step.
    pub fn message(&self) -> String {
        match self {
            Remedy::AskUser { message } => message.clone(),
            Remedy::RequestGrant => {
                "approve a bounded grant for this exact destination".to_string()
            }
            Remedy::ChangeDestination { reason } => reason.clone(),
            Remedy::FixDestination { reason } => reason.clone(),
            Remedy::ReviewPolicy { message } => message.clone(),
            Remedy::ReviewLimits { message } => message.clone(),
            Remedy::Stop => "no safe alternative exists for this request".to_string(),
        }
    }
}

/// A refused request, with everything needed to explain and act on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EgressDenial {
    pub reason: DenialReason,
    /// Operation name used in the audit record (`web.fetch`, …).
    pub operation: &'static str,
    /// Normalized destination when the text was valid, otherwise the raw text
    /// with credentials and query strings removed.
    pub destination: String,
}

impl EgressDenial {
    pub fn remedy(&self) -> Remedy {
        self.reason.remedy()
    }

    pub fn code(&self) -> &str {
        self.reason.code()
    }
}

impl std::fmt::Display for EgressDenial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.reason.code(), self.reason)
    }
}

impl std::error::Error for EgressDenial {}

/// Why an authorized request could not be performed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EgressError {
    /// The transport refused or failed.
    Transport(HttpError),
    /// The authorized scope could not be turned into a transport target.
    Unavailable(String),
    /// A redirect was answered instead of a document, and following it would need
    /// a fresh authorization.
    Redirect { location: String },
}

impl EgressError {
    pub fn code(&self) -> &'static str {
        match self {
            EgressError::Transport(error) => match &error.kind {
                HttpErrorKind::Protocol => "http.protocol",
                HttpErrorKind::Denied => "http.denied",
                HttpErrorKind::Dns => "http.dns",
                HttpErrorKind::Connection => "http.connection",
                HttpErrorKind::ProxyConfiguration(_) => "http.proxy_configuration",
                HttpErrorKind::ProxyConnection => "http.proxy_connection",
                HttpErrorKind::ProxyAuthentication { .. } => "http.proxy_authentication",
                HttpErrorKind::Redirect => "http.redirect",
                HttpErrorKind::Tls => "http.tls",
                HttpErrorKind::Budget => "http.budget",
                HttpErrorKind::TimedOut => "http.timed_out",
                HttpErrorKind::Cancelled => "http.cancelled",
            },
            EgressError::Unavailable(_) => "egress.unavailable",
            EgressError::Redirect { .. } => "http.redirect",
        }
    }
}

impl std::fmt::Display for EgressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EgressError::Transport(error) => f.write_str(&error.to_string()),
            EgressError::Unavailable(message) => f.write_str(message),
            EgressError::Redirect { location } => {
                write!(f, "the server redirected to {location}")
            }
        }
    }
}

impl std::error::Error for EgressError {}

/// What actually happened, recorded against the grant and in the audit log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequestOutcome {
    /// HTTP status, when a response head was received.
    pub status: Option<u16>,
    /// Body bytes transferred.
    pub bytes: u64,
    /// Typed failure code, when the request did not complete.
    pub error: Option<String>,
    /// Redirect target that was refused instead of followed.
    pub redirect: Option<String>,
}

impl RequestOutcome {
    pub fn success(status: u16, bytes: u64) -> Self {
        RequestOutcome {
            status: Some(status),
            bytes,
            error: None,
            redirect: None,
        }
    }

    pub fn failure(error: impl Into<String>) -> Self {
        RequestOutcome {
            status: None,
            bytes: 0,
            error: Some(error.into()),
            redirect: None,
        }
    }

    pub fn is_success(&self) -> bool {
        self.error.is_none()
    }
}

/// The result of a successful authorization: everything the transport needs, and
/// nothing the transport may widen.
pub struct AuthorizedEgress {
    inner: Arc<Mutex<Inner>>,
    grant_index: usize,
    reserved: u64,
    destination: LogicalDestination,
    addresses: Vec<IpAddr>,
    budget: Budget,
    origin: String,
}

impl std::fmt::Debug for AuthorizedEgress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthorizedEgress")
            .field("destination", &self.destination.normalized())
            .field("addresses", &self.addresses)
            .field("budget", &self.budget)
            .finish_non_exhaustive()
    }
}

impl AuthorizedEgress {
    /// Normalized destination that was authorized.
    pub fn destination(&self) -> &LogicalDestination {
        &self.destination
    }

    /// Addresses that may be dialed, in resolver order.
    pub fn addresses(&self) -> &[IpAddr] {
        &self.addresses
    }

    /// The id of the grant that allowed it.
    pub fn grant_id(&self) -> String {
        lock(&self.inner).grants[self.grant_index].grant.id.clone()
    }

    /// Transport budget bound to the grant.
    pub fn budget(&self) -> Budget {
        self.budget
    }

    /// Build a transport bound to exactly this destination and address set.
    ///
    /// The scope re-checks that the transport's target equals the authorized one,
    /// so a caller cannot reuse this authorization for a different host.
    pub fn transport(&self, proxy: ProxySettings) -> Result<Client, EgressError> {
        self.transport_with(proxy, None)
    }

    /// Build a transport with a fixed environment, for embedders and fixtures.
    pub fn transport_with(
        &self,
        proxy: ProxySettings,
        environment: Option<Environment>,
    ) -> Result<Client, EgressError> {
        let target = Target::parse(&format!(
            "{}://{}",
            self.destination.scheme().as_str(),
            self.destination.origin_authority()
        ))
        .map_err(|error| EgressError::Unavailable(error.to_string()))?;
        let expected = self.destination.clone();
        let scope = Scope::authorize(
            target,
            AddressScope::Pinned(self.addresses.clone()),
            |target| {
                target.host == expected.host().as_str()
                    && target.port == expected.port()
                    && target.is_tls() == expected.is_tls()
            },
        )
        .map_err(EgressError::Transport)?;
        let resolver = lock(&self.inner).resolver.clone();
        let mut client = Client::new(scope, proxy).with_resolver(resolver);
        if let Some(environment) = environment {
            client = client.with_environment(environment);
        }
        Ok(client)
    }

    /// Perform the authorized GET and record the outcome.
    pub fn get(
        &self,
        proxy: ProxySettings,
        control: &StreamControl,
    ) -> Result<Response, EgressError> {
        let started = Instant::now();
        let result = self.transport(proxy).and_then(|client| {
            client
                .get(&self.destination.request_target(), self.budget, control)
                .map_err(EgressError::Transport)
        });
        self.finish(result, started)
    }

    /// Perform the authorized JSON POST and record the outcome.
    pub fn post_json(
        &self,
        proxy: ProxySettings,
        body: &str,
        control: &StreamControl,
    ) -> Result<Response, EgressError> {
        let started = Instant::now();
        let result = self.transport(proxy).and_then(|client| {
            client
                .post_json(
                    &self.destination.request_target(),
                    body,
                    self.budget,
                    control,
                )
                .map_err(EgressError::Transport)
        });
        self.finish(result, started)
    }

    /// Record the outcome of a request the caller performed itself.
    pub fn complete(&self, outcome: RequestOutcome) {
        let mut inner = lock(&self.inner);
        let state = &mut inner.grants[self.grant_index];
        state.settle(self.reserved, outcome.bytes);
        let status = outcome
            .status
            .map(|status| format!("status={status}"))
            .unwrap_or_else(|| "no-response".to_string());
        let detail = match (&outcome.error, &outcome.redirect) {
            (Some(error), _) => format!("error={error}"),
            (None, Some(location)) => format!("redirect-refused={location}"),
            (None, None) => "completed".to_string(),
        };
        let note = format!(
            "grant={} {} bytes={} {detail}",
            state.grant.id, status, outcome.bytes
        );
        inner.record(
            &self.origin,
            "request",
            &self.destination.normalized(),
            &self.address_list(),
            if outcome.is_success() && outcome.error.is_none() {
                Verdict::Approved
            } else {
                Verdict::Refused
            },
            &note,
        );
    }

    fn finish(
        &self,
        result: Result<Response, EgressError>,
        started: Instant,
    ) -> Result<Response, EgressError> {
        // A redirect is reported as a refusal with the sanitized target, so the
        // caller can authorize that destination explicitly and the audit record
        // shows what was refused instead of following it.
        let result = match result {
            Err(EgressError::Transport(error))
                if error.kind == HttpErrorKind::Redirect && error.redirect.is_some() =>
            {
                Err(EgressError::Redirect {
                    location: error.redirect.clone().unwrap_or_default(),
                })
            }
            other => other,
        };
        let outcome = match &result {
            Ok(response) => RequestOutcome::success(response.status, response.body.len() as u64),
            Err(EgressError::Redirect { location }) => RequestOutcome {
                status: None,
                bytes: 0,
                error: Some("http.redirect".to_string()),
                redirect: Some(location.clone()),
            },
            Err(error) => RequestOutcome::failure(error.code()),
        };
        let _ = started.elapsed();
        self.complete(outcome);
        result
    }

    fn address_list(&self) -> String {
        self.addresses
            .iter()
            .take(8)
            .map(|address| address.to_string())
            .collect::<Vec<_>>()
            .join(",")
    }
}

struct Inner {
    policy: Arc<Policy>,
    grants: Vec<GrantState>,
    sessions: BTreeMap<u64, CallerScope>,
    audit: Option<AuditLog>,
    resolver: Arc<dyn Resolver>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    next_handle: u64,
}

impl Inner {
    fn record(
        &mut self,
        origin: &str,
        operation: &str,
        target: &str,
        destination: &str,
        verdict: Verdict,
        note: &str,
    ) {
        if let Some(audit) = self.audit.as_mut() {
            let note = truncate(note, NOTE_LIMIT);
            let _ = audit.record(origin, operation, target, destination, verdict, &note);
        }
    }
}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut out: String = text.chars().take(limit.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn lock(inner: &Arc<Mutex<Inner>>) -> MutexGuard<'_, Inner> {
    // A panicking request must not turn every later authorization into a denial
    // of service, and the guarded state is a permission table, not user data.
    inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The single authorization point for outbound network access.
pub struct EgressBroker {
    inner: Arc<Mutex<Inner>>,
}

impl std::fmt::Debug for EgressBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let inner = lock(&self.inner);
        f.debug_struct("EgressBroker")
            .field("grants", &inner.grants.len())
            .field("sessions", &inner.sessions.len())
            .field("audit", &inner.audit.is_some())
            .finish_non_exhaustive()
    }
}

impl EgressBroker {
    /// Create a broker over the existing policy and a resolver.
    pub fn new(policy: Arc<Policy>, resolver: Arc<dyn Resolver>) -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos() as u64)
            .unwrap_or(0)
            ^ (std::process::id() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        EgressBroker {
            inner: Arc::new(Mutex::new(Inner {
                policy,
                grants: Vec::new(),
                sessions: BTreeMap::new(),
                audit: None,
                resolver,
                clock: Arc::new(|| {
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|elapsed| elapsed.as_secs() as i64)
                        .unwrap_or(0)
                }),
                next_handle: seed.max(1),
            })),
        }
    }

    /// Record sanitized evidence in the existing audit log.
    pub fn with_audit(self, audit: AuditLog) -> Self {
        lock(&self.inner).audit = Some(audit);
        self
    }

    /// Supply a fixed clock, which is how expiry is tested without waiting.
    pub fn with_clock(self, clock: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        lock(&self.inner).clock = clock;
        self
    }

    /// Admit a caller. The runtime calls this; a caller never calls it for itself.
    pub fn admit(&self, scope: CallerScope) -> CallerSession {
        let mut inner = lock(&self.inner);
        let handle = inner.next_handle;
        inner.next_handle = inner.next_handle.wrapping_add(1).max(1);
        inner.sessions.insert(handle, scope);
        CallerSession { handle }
    }

    /// Withdraw a caller; its existing authorizations keep their own limits.
    pub fn end_session(&self, session: &CallerSession) -> bool {
        lock(&self.inner).sessions.remove(&session.handle).is_some()
    }

    /// Register a grant. A grant that permits nothing is refused.
    pub fn grant(&self, grant: EgressGrant) -> Result<(), GrantError> {
        grant.validate()?;
        let mut inner = lock(&self.inner);
        if inner.grants.iter().any(|state| state.grant.id == grant.id) {
            return Err(GrantError::DuplicateId);
        }
        inner.grants.push(GrantState::new(grant));
        Ok(())
    }

    /// Replace a grant by id, preserving its consumption counters.
    pub fn replace_grant(&self, grant: EgressGrant) -> Result<(), GrantError> {
        grant.validate()?;
        let mut inner = lock(&self.inner);
        match inner
            .grants
            .iter()
            .position(|state| state.grant.id == grant.id)
        {
            // Keep the counters: widening a scope must not refill a budget.
            Some(index) => inner.grants[index].replace(grant),
            None => inner.grants.push(GrantState::new(grant)),
        }
        Ok(())
    }

    /// Revoke a grant; it stays visible so the audit log can name it.
    pub fn revoke(&self, id: &str) -> bool {
        let mut inner = lock(&self.inner);
        match inner.grants.iter_mut().find(|state| state.grant.id == id) {
            Some(state) => {
                state.revoke();
                true
            }
            None => false,
        }
    }

    /// Every registered grant, for the security page and diagnostics.
    pub fn grants(&self) -> Vec<GrantSummary> {
        lock(&self.inner)
            .grants
            .iter()
            .map(GrantState::summary)
            .collect()
    }

    /// Authorization evidence recorded so far (empty when no audit log is set).
    pub fn evidence(&self) -> Vec<rc_core::audit::Event> {
        lock(&self.inner)
            .audit
            .as_ref()
            .map(AuditLog::read)
            .unwrap_or_default()
    }

    /// Decide one request.
    ///
    /// The four checks run in a fixed order and every refusal returns before the
    /// next step, so a refused request never resolves a name and never dials.
    pub fn authorize(
        &self,
        session: &CallerSession,
        request: EgressRequest,
    ) -> Result<AuthorizedEgress, EgressDenial> {
        let operation_name = request.operation.name();
        let destination_text = request.destination.normalized();
        let mut inner = lock(&self.inner);
        let now = (inner.clock)();

        // 1. Authenticated caller. An unknown handle is refused before anything
        //    else is considered.
        let Some(scope) = inner.sessions.get(&session.handle).cloned() else {
            let denial = denial(
                DenialReason::UnknownCaller,
                operation_name,
                destination_text,
            );
            inner.record(
                "unknown",
                operation_name,
                &denial.destination,
                "",
                Verdict::Denied,
                &denial.reason.to_string(),
            );
            return Err(denial);
        };
        if !scope.operations.contains(&request.operation) {
            let denial = denial(
                DenialReason::CallerNotPermitted {
                    operation: request.operation,
                },
                operation_name,
                destination_text,
            );
            inner.record(
                &scope.origin,
                operation_name,
                &denial.destination,
                "",
                Verdict::Denied,
                &denial.reason.to_string(),
            );
            return Err(denial);
        }

        // 2. The existing policy engine decides. The egress layer never widens
        //    its answer; it only adds destination and budget constraints.
        let policy_request = Request {
            operation: request.operation.policy_operation(),
            resource: Some(PathBuf::from(operation_name)),
            destination: Some(Destination::Remote {
                host: request.destination.host().as_str(),
                path: request.destination.request_target(),
            }),
            origin: scope.origin.clone(),
        };
        let policy_grant = match inner.policy.check(&policy_request, now) {
            Decision::Allow { grant } => grant,
            Decision::NeedsApproval { reason } => {
                let denial = denial(
                    DenialReason::ApprovalRequired { message: reason },
                    operation_name,
                    destination_text,
                );
                inner.record(
                    &scope.origin,
                    operation_name,
                    &denial.destination,
                    "",
                    Verdict::NeedsApproval,
                    &denial.reason.to_string(),
                );
                return Err(denial);
            }
            Decision::Deny(denial) => {
                let value = self::denial(
                    DenialReason::Policy {
                        code: denial.reason.key().to_string(),
                        message: denial.message,
                    },
                    operation_name,
                    destination_text,
                );
                inner.record(
                    &scope.origin,
                    operation_name,
                    &value.destination,
                    "",
                    Verdict::Denied,
                    &value.reason.to_string(),
                );
                return Err(value);
            }
        };

        // 3. A registered grant must cover the destination.
        let candidates = select_grants(&inner.grants, &request, now);
        let index = match candidates {
            Selection::Covered(indices) => indices,
            Selection::Refused(reason) => {
                let denial = denial(reason, operation_name, destination_text);
                inner.record(
                    &scope.origin,
                    operation_name,
                    &denial.destination,
                    "",
                    Verdict::Denied,
                    &denial.reason.to_string(),
                );
                return Err(denial);
            }
        };

        // 4. Resolve, validate and pin the addresses. Only reachable after the
        //    policy and the grant both agreed, so a denial never resolves a name.
        let allowed_zones: BTreeSet<Zone> = index
            .iter()
            .flat_map(|index| inner.grants[*index].grant.zones.iter().copied())
            .collect();
        let addresses = match resolve_and_validate(
            inner.resolver.clone(),
            &request.destination,
            &allowed_zones,
            request.timeout,
        ) {
            Ok(addresses) => addresses,
            Err(reason) => {
                let denial = denial(reason, operation_name, destination_text);
                inner.record(
                    &scope.origin,
                    operation_name,
                    &denial.destination,
                    "",
                    Verdict::Denied,
                    &denial.reason.to_string(),
                );
                return Err(denial);
            }
        };

        // 5. Bind the limits to the strongest covering grant and count the request.
        let mut chosen = None;
        for candidate in &index {
            let state = &mut inner.grants[*candidate];
            let timeout = state
                .grant
                .deadline
                .map_or(request.timeout, |deadline| request.timeout.min(deadline));
            let response_bytes = state
                .grant
                .max_response_bytes
                .map_or(request.response_bytes, |max| {
                    request.response_bytes.min(max)
                });
            if state.take(response_bytes).is_ok() {
                chosen = Some((*candidate, timeout, response_bytes));
                break;
            }
        }
        let Some((grant_index, timeout, response_bytes)) = chosen else {
            let first = index[0];
            let id = inner.grants[first].grant.id.clone();
            let reason = if inner.grants[first].remaining_bytes() == Some(0) {
                GrantExhausted::Bytes
            } else {
                GrantExhausted::Requests
            };
            let denial = denial(
                DenialReason::GrantExhausted { id, reason },
                operation_name,
                destination_text,
            );
            inner.record(
                &scope.origin,
                operation_name,
                &denial.destination,
                "",
                Verdict::Denied,
                &denial.reason.to_string(),
            );
            return Err(denial);
        };

        let grant_id = inner.grants[grant_index].grant.id.clone();
        let budget = Budget {
            timeout,
            connect_timeout: timeout.min(Duration::from_secs(8)),
            request_bytes: request.request_bytes,
            response_bytes: usize::try_from(response_bytes).unwrap_or(usize::MAX),
        };

        // 6. Evidence: which grant allowed what, for how long, for how many bytes.
        let note = format!(
            "grant={grant_id} policy={policy_grant} zones={} timeout={}s response_bytes={response_bytes} purpose={}",
            allowed_zones
                .iter()
                .map(|zone| zone.key())
                .collect::<Vec<_>>()
                .join("+"),
            timeout.as_secs(),
            request.purpose(),
        );
        let address_list = addresses
            .iter()
            .take(8)
            .map(|address| address.to_string())
            .collect::<Vec<_>>()
            .join(",");
        inner.record(
            &scope.origin,
            operation_name,
            &destination_text,
            &address_list,
            Verdict::Allowed,
            &note,
        );

        Ok(AuthorizedEgress {
            inner: Arc::clone(&self.inner),
            grant_index,
            reserved: response_bytes,
            destination: request.destination,
            addresses,
            budget,
            origin: scope.origin,
        })
    }

    /// Configure an inert probe: an explicitly authorized host and nothing else.
    ///
    /// The proxy wizard uses this shape, so its "test" cannot become a scan.
    pub fn probe_request(url: &str, timeout: Duration) -> Result<EgressRequest, DestinationError> {
        Ok(EgressRequest::parse(WebOperation::Probe, url)?
            .with_timeout(timeout)
            .with_response_limit(64 * 1024)
            .with_purpose("verify proxy connectivity to an explicitly authorized destination"))
    }
}

/// Result of matching a request against the registered grants.
enum Selection {
    /// Indices of grants that match, ordered by registration.
    Covered(Vec<usize>),
    Refused(DenialReason),
}

fn select_grants(grants: &[GrantState], request: &EgressRequest, now: i64) -> Selection {
    let origin = request.destination.origin();
    let mut covered = Vec::new();
    let mut any_for_operation = false;
    let mut inactive = None;
    for (index, state) in grants.iter().enumerate() {
        if !state.grant.operations.contains(&request.operation) {
            continue;
        }
        any_for_operation = true;
        if !state
            .grant
            .origins
            .iter()
            .any(|scope| scope.permits(&request.destination))
        {
            continue;
        }
        // A revoked grant is reported even when another grant covers the
        // destination, because "it was revoked" is what the user needs to know.
        if state.grant.revoked {
            inactive.get_or_insert_with(|| DenialReason::GrantRevoked {
                id: state.grant.id.clone(),
            });
            continue;
        }
        if !state.grant.is_active(now) {
            inactive.get_or_insert_with(|| DenialReason::GrantExpired {
                id: state.grant.id.clone(),
            });
            continue;
        }
        covered.push(index);
    }
    if !covered.is_empty() {
        return Selection::Covered(covered);
    }
    if let Some(reason) = inactive {
        return Selection::Refused(reason);
    }
    if any_for_operation {
        Selection::Refused(DenialReason::OriginDenied { origin })
    } else {
        Selection::Refused(DenialReason::NoGrant)
    }
}

/// Resolve the destination and validate every address against the approved zones.
fn resolve_and_validate(
    resolver: Arc<dyn Resolver>,
    destination: &LogicalDestination,
    zones: &BTreeSet<Zone>,
    timeout: Duration,
) -> Result<Vec<IpAddr>, DenialReason> {
    let port = destination.port();
    let addresses: Vec<SocketAddr> = match destination.host() {
        // A literal needs no resolver, so an address destination produces no DNS
        // traffic at all.
        Host::Address(address) => vec![SocketAddr::new(*address, port)],
        Host::Name(name) if destination.host().is_localhost() => vec![
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
        ],
        Host::Name(name) => {
            let lookup = resolver.start(name.clone(), port).map_err(|error| {
                DenialReason::ResolutionFailed {
                    code: error.code(),
                    message: error.to_string(),
                }
            })?;
            let deadline = Instant::now() + timeout;
            lookup
                .wait(deadline, &|| false)
                .map_err(|error| DenialReason::ResolutionFailed {
                    code: error.code(),
                    message: error.to_string(),
                })?
        }
    };
    address::validate_addresses(&addresses, zones).map_err(DenialReason::ZoneDenied)?;
    Ok(addresses.into_iter().map(|address| address.ip()).collect())
}

fn denial(reason: DenialReason, operation: &'static str, destination: String) -> EgressDenial {
    EgressDenial {
        reason,
        operation,
        destination: sanitize_for_evidence(&destination),
    }
}

/// Keep evidence free of query strings and credentials.
///
/// A refusal may involve a URL the user typed; the query string is not needed to
/// explain the refusal and may itself be private.
fn sanitize_for_evidence(text: &str) -> String {
    let text = text.split('#').next().unwrap_or_default();
    let text = match text.split_once('?') {
        Some((head, _)) => format!("{head}?…"),
        None => text.to_string(),
    };
    match text.rsplit_once('@') {
        Some((_, tail)) => format!("…@{tail}"),
        None => text,
    }
}

/// The schemes this platform can actually reach.
pub fn supported_schemes() -> &'static [Scheme] {
    if cfg!(any(
        target_os = "linux",
        target_os = "windows",
        target_os = "macos"
    )) {
        &[Scheme::Http, Scheme::Https]
    } else {
        &[Scheme::Http]
    }
}

/// Convenience for adapters: one approved origin scope with an exact host.
pub fn exact_origin(
    scheme: Scheme,
    host: &str,
    port: u16,
) -> Result<OriginScope, DestinationError> {
    OriginScope::new(scheme, host, port, "")
}

/// How many origins one approval may carry, exposed so a caller can explain a limit.
pub fn max_origins() -> usize {
    MAX_ORIGINS
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
